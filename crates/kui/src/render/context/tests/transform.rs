use super::super::*;

#[test]
fn test_transform_stack_initial() {
    let ctx = RenderContext::new();
    assert!(ctx.current_transform().is_identity());
    assert!(!ctx.has_transform());
}

#[test]
fn test_transform_push_pop() {
    use crate::layout::Transform2D;

    let mut ctx = RenderContext::new();

    ctx.push_transform(Transform2D::translate(10.0, 20.0));
    assert!(ctx.has_transform());
    assert_eq!(
        ctx.current_transform().translation(),
        Point::new(10.0, 20.0)
    );

    ctx.pop_transform();
    assert!(ctx.current_transform().is_identity());
}

#[test]
fn transform_stack_updates_property_tree_refs() {
    use crate::layout::Transform2D;
    use crate::render::{PropertyNodeRefs, TransformNodeId};

    let mut ctx = RenderContext::new();

    assert_eq!(ctx.current_property_refs(), PropertyNodeRefs::ROOT);

    ctx.push_transform(Transform2D::translate(10.0, 20.0));
    let refs = ctx.current_property_refs();
    assert_ne!(refs.transform, TransformNodeId::ROOT);
    assert_eq!(
        ctx.property_trees()
            .transform_world(refs.transform)
            .transform_point(Point::new(5.0, 5.0)),
        Point::new(15.0, 25.0)
    );

    ctx.pop_transform();
    assert_eq!(ctx.current_property_refs(), PropertyNodeRefs::ROOT);
}

#[test]
fn test_transform_compose() {
    use crate::layout::Transform2D;

    let mut ctx = RenderContext::new();

    ctx.push_transform(Transform2D::translate(10.0, 10.0));
    ctx.push_transform(Transform2D::translate(5.0, 5.0));

    // Composed transform: translate(15, 15)
    let p = ctx.transform_point(Point::ZERO);
    assert_eq!(p, Point::new(15.0, 15.0));

    ctx.pop_transform();
    let p = ctx.transform_point(Point::ZERO);
    assert_eq!(p, Point::new(10.0, 10.0));

    ctx.pop_transform();
    let p = ctx.transform_point(Point::ZERO);
    assert_eq!(p, Point::ZERO);
}

#[test]
fn test_with_transform() {
    use crate::layout::Transform2D;

    let mut ctx = RenderContext::new();

    ctx.with_transform(Transform2D::translate(10.0, 20.0), |ctx| {
        assert!(ctx.has_transform());
        let p = ctx.transform_point(Point::ZERO);
        assert_eq!(p, Point::new(10.0, 20.0));
    });

    assert!(!ctx.has_transform());
}

#[test]
fn test_transform_rect() {
    use crate::layout::Transform2D;

    let mut ctx = RenderContext::new();
    ctx.push_transform(Transform2D::translate(100.0, 50.0));

    let rect = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
    let transformed = ctx.transform_rect(rect);

    assert_eq!(transformed.origin, Point::new(100.0, 50.0));
    assert_eq!(transformed.size.width, 10.0);
    assert_eq!(transformed.size.height, 10.0);
}

#[test]
fn test_transform_affects_fill_rect() {
    use crate::layout::Transform2D;

    let mut ctx = RenderContext::new();
    ctx.push_transform(Transform2D::translate(100.0, 100.0));

    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 50.0, 50.0), Color::RED);

    assert_eq!(ctx.len(), 1);
    if let Primitive::Rect(r) = &ctx.primitives()[0] {
        // Post-ADR-003: bounds are local; transform carries the local→world
        // mapping. World bounds are resolved on demand.
        assert_eq!(r.bounds.origin, Point::new(0.0, 0.0));
        assert_eq!(r.world_bounds().origin, Point::new(100.0, 100.0));
    } else {
        panic!("Expected Rect primitive");
    }
}

/// The point of C1 Phase 2(Rect): two emissions of the same local rect under
/// different outer transforms must produce primitives with bitwise-identical
/// `bounds` (the transform difference lives entirely in the `transform`
/// field). This is the precondition that unlocks `Arc<RecordedPrimitives>`
/// reuse across transform-only frame changes — without it, transform
/// animations break primitive caching.
#[test]
fn fill_rect_bounds_are_stable_across_outer_transform_changes() {
    use crate::layout::Transform2D;

    let mut ctx_a = RenderContext::new();
    ctx_a.push_transform(Transform2D::translate(0.0, 0.0));
    ctx_a.fill_rect(Rect::from_xywh(10.0, 20.0, 30.0, 40.0), Color::RED);

    let mut ctx_b = RenderContext::new();
    ctx_b.push_transform(Transform2D::translate(50.0, 75.0));
    ctx_b.fill_rect(Rect::from_xywh(10.0, 20.0, 30.0, 40.0), Color::RED);

    let Primitive::Rect(a) = &ctx_a.primitives()[0] else {
        panic!("expected rect");
    };
    let Primitive::Rect(b) = &ctx_b.primitives()[0] else {
        panic!("expected rect");
    };

    // Local bounds identical across transforms.
    assert_eq!(a.bounds, b.bounds);
    assert_eq!(a.bounds, Rect::from_xywh(10.0, 20.0, 30.0, 40.0));
    // Fill identical.
    assert_eq!(a.fill, b.fill);
    // Only the transform differs.
    assert_ne!(a.transform, b.transform);
    // World bounds still resolve correctly via the transform.
    assert_eq!(a.world_bounds().origin, Point::new(10.0, 20.0));
    assert_eq!(b.world_bounds().origin, Point::new(60.0, 95.0));
}

#[test]
fn test_transform_affects_line() {
    use crate::layout::Transform2D;

    let mut ctx = RenderContext::new();
    ctx.push_transform(Transform2D::translate(10.0, 20.0));

    ctx.draw_line(
        Point::new(0.0, 0.0),
        Point::new(100.0, 100.0),
        Stroke::new(Color::WHITE, 1.0),
    );

    assert_eq!(ctx.len(), 1);
    if let Primitive::Line(l) = &ctx.primitives()[0] {
        // C1 Phase 5(Line): start/end are LOCAL; transform carries the
        // local→world mapping. world_start()/world_end() resolve on demand.
        assert_eq!(l.start, Point::new(0.0, 0.0));
        assert_eq!(l.end, Point::new(100.0, 100.0));
        assert_eq!(l.transform, Transform2D::translate(10.0, 20.0));
        assert_eq!(l.world_start(), Point::new(10.0, 20.0));
        assert_eq!(l.world_end(), Point::new(110.0, 120.0));
    } else {
        panic!("Expected Line primitive");
    }
}

/// Mirror of [`fill_rect_bounds_are_stable_across_outer_transform_changes`]:
/// two emissions of the same local line under different outer transforms must
/// produce `LinePrimitive`s with bitwise-identical `start`/`end` so the
/// `Arc<RecordedPrimitives>` cache can reuse them across transform-only frame
/// changes. The transform difference lives entirely in the `transform` field.
#[test]
fn draw_line_bounds_are_stable_across_outer_transform_changes() {
    use crate::layout::Transform2D;

    let mut ctx_a = RenderContext::new();
    ctx_a.push_transform(Transform2D::translate(0.0, 0.0));
    ctx_a.draw_line(
        Point::new(10.0, 20.0),
        Point::new(110.0, 120.0),
        Stroke::new(Color::RED, 1.0),
    );

    let mut ctx_b = RenderContext::new();
    ctx_b.push_transform(Transform2D::translate(50.0, 75.0));
    ctx_b.draw_line(
        Point::new(10.0, 20.0),
        Point::new(110.0, 120.0),
        Stroke::new(Color::RED, 1.0),
    );

    let Primitive::Line(a) = &ctx_a.primitives()[0] else {
        panic!("expected line");
    };
    let Primitive::Line(b) = &ctx_b.primitives()[0] else {
        panic!("expected line");
    };

    // Local endpoints identical across transforms.
    assert_eq!(a.start, b.start);
    assert_eq!(a.end, b.end);
    assert_eq!(a.start, Point::new(10.0, 20.0));
    assert_eq!(a.end, Point::new(110.0, 120.0));
    // Stroke identical.
    assert_eq!(a.stroke, b.stroke);
    // Only the transform differs.
    assert_ne!(a.transform, b.transform);
    // World endpoints still resolve correctly via the transform.
    assert_eq!(a.world_start(), Point::new(10.0, 20.0));
    assert_eq!(b.world_start(), Point::new(60.0, 95.0));
}

#[test]
fn test_transform_clear_resets() {
    use crate::layout::Transform2D;
    use crate::render::PropertyNodeRefs;

    let mut ctx = RenderContext::new();
    ctx.push_transform(Transform2D::translate(10.0, 20.0));
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 50.0, 50.0), Color::RED);

    ctx.clear();

    assert!(ctx.is_empty());
    assert!(ctx.current_transform().is_identity());
    assert_eq!(ctx.current_property_refs(), PropertyNodeRefs::ROOT);
}

#[test]
fn test_sub_context_inherits_transform() {
    use crate::layout::Transform2D;

    let mut ctx = RenderContext::new();
    ctx.push_transform(Transform2D::translate(10.0, 20.0));

    let sub = ctx.sub_context();
    assert_eq!(sub.current_transform(), ctx.current_transform());
}
