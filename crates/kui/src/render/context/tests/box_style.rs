use super::super::*;

#[test]
fn test_box_style_default() {
    let style = BoxStyle::default();
    assert!(style.fill.is_none());
    assert!(style.stroke.is_none());
    assert_eq!(style.corner_radii, CornerRadii::ZERO);
}

#[test]
fn test_box_style() {
    let style = BoxStyle::new()
        .fill(Color::BLUE)
        .stroke(Stroke::new(Color::WHITE, 2.0))
        .corner_radius(8.0);

    assert_eq!(style.fill, Some(crate::style::Paint::Solid(Color::BLUE)));
    assert!(style.stroke.is_some());
    assert_eq!(style.corner_radii, CornerRadii::all(8.0));
}

#[test]
fn test_box_style_corner_radii() {
    let style = BoxStyle::new().corner_radii(CornerRadii::new(1.0, 2.0, 3.0, 4.0));
    assert_eq!(style.corner_radii.top_left, 1.0);
    assert_eq!(style.corner_radii.top_right, 2.0);
}

#[test]
fn test_shape_builder_default() {
    let builder = ShapeBuilder::default();
    if let Primitive::Group(g) = builder.build() {
        assert!(g.is_empty());
    }
}

#[test]
fn test_shape_builder() {
    let shape = ShapeBuilder::new()
        .fill_rect(Rect::from_xywh(0.0, 0.0, 100.0, 100.0), Color::BLUE)
        .fill_circle(Point::new(50.0, 50.0), 20.0, Color::WHITE)
        .build();

    if let Primitive::Group(g) = shape {
        assert_eq!(g.len(), 2);
    } else {
        panic!("Expected Group");
    }
}

#[test]
fn test_shape_builder_build_clipped() {
    let shape = ShapeBuilder::new()
        .fill_rect(Rect::from_xywh(0.0, 0.0, 100.0, 100.0), Color::BLUE)
        .build_clipped(Rect::from_xywh(0.0, 0.0, 50.0, 50.0));

    if let Primitive::Group(g) = shape {
        assert!(g.clip.is_some());
    } else {
        panic!("Expected Group");
    }
}

#[test]
fn test_shape_builder_emit() {
    let mut ctx = RenderContext::new();

    ShapeBuilder::new()
        .fill_rect(Rect::from_xywh(0.0, 0.0, 50.0, 50.0), Color::RED)
        .line(
            Point::new(0.0, 0.0),
            Point::new(50.0, 50.0),
            Stroke::new(Color::WHITE, 1.0),
        )
        .emit(&mut ctx);

    assert_eq!(ctx.len(), 2);
}
