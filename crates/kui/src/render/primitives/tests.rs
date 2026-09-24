use super::*;

#[test]
fn test_rect_primitive() {
    let rect = RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 100.0, 50.0))
        .fill(Color::RED)
        .corner_radius(8.0);

    assert!(rect.is_visible());
    assert_eq!(rect.fill, Some(Paint::Solid(Color::RED)));
    assert_eq!(rect.corner_radii, CornerRadii::all(8.0));
}

#[test]
fn rect_primitive_accepts_gradient_fill() {
    use crate::style::{GradientStop, UnitPoint};
    let rect =
        RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 10.0, 10.0)).fill(Paint::radial_ellipse(
            UnitPoint::CENTER,
            5.0,
            5.0,
            [
                GradientStop::new(0.0, Color::WHITE),
                GradientStop::new(1.0, Color::BLACK),
            ],
        ));
    assert!(rect.is_visible());
    match &rect.fill {
        Some(Paint::RadialGradient { stops, .. }) => assert_eq!(stops.len(), 2),
        _ => panic!("expected radial gradient fill"),
    }
}

#[test]
fn rect_primitive_transparent_paint_is_invisible() {
    let rect = RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 10.0, 10.0)).fill(Color::TRANSPARENT);
    assert!(!rect.is_visible());
}

#[test]
fn test_circle_primitive() {
    let circle = CirclePrimitive::circle(Point::new(50.0, 50.0), 25.0).fill(Color::BLUE);

    assert!(circle.is_visible());
    let bounds = circle.bounds();
    assert_eq!(bounds.left(), 25.0);
    assert_eq!(bounds.top(), 25.0);
    assert_eq!(bounds.width(), 50.0);
    assert_eq!(bounds.height(), 50.0);
}

#[test]
fn test_line_primitive() {
    let line = LinePrimitive::new(
        Point::new(0.0, 0.0),
        Point::new(100.0, 100.0),
        Stroke::new(Color::WHITE, 2.0),
    );

    assert!(line.is_visible());
    assert!((line.length() - 141.42).abs() < 0.1);
}

#[test]
fn test_line_primitive_dashed() {
    let line = LinePrimitive::dashed(
        Point::new(0.0, 0.0),
        Point::new(100.0, 0.0),
        Stroke::new(Color::WHITE, 1.0),
        DashPattern::new(4.0, 4.0),
    );

    assert!(line.dash.is_some());
    assert_eq!(line.dash.unwrap().dash, 4.0);
}

#[test]
fn test_text_primitive() {
    let text = TextPrimitive::new("Hello", Point::new(10.0, 20.0))
        .font_size(16.0)
        .color(Color::WHITE);

    assert!(!text.is_empty());
    assert_eq!(text.style.font_size, 16.0);
}

#[test]
fn positioned_text_uses_alignment_as_position_anchor() {
    let text = TextPrimitive::new("Hello", Point::new(50.0, 40.0)).align(Align2::CENTER_CENTER);

    assert_eq!(
        text.layout_bounds_for_size(Size::new(20.0, 10.0)),
        Rect::from_xywh(40.0, 35.0, 20.0, 10.0)
    );
    assert_eq!(
        text.visual_bounds_for_size(Size::new(20.0, 10.0)),
        Rect::from_xywh(40.0, 35.0, 20.0, 10.0)
    );
}

#[test]
fn text_in_explicit_rect_aligns_visual_bounds_inside_layout_bounds() {
    let mut text = TextPrimitive::new("Hello", Point::new(10.0, 20.0)).align(Align2::RIGHT_BOTTOM);
    text.max_width = Some(100.0);
    text.bounds_height = Some(40.0);

    assert_eq!(
        text.layout_bounds_for_size(Size::new(30.0, 12.0)),
        Rect::from_xywh(10.0, 20.0, 100.0, 40.0)
    );
    assert_eq!(
        text.visual_bounds_for_size(Size::new(30.0, 12.0)),
        Rect::from_xywh(80.0, 48.0, 30.0, 12.0)
    );
}

#[test]
fn transformed_text_scales_style_metrics_and_layout_bounds() {
    let mut text = TextPrimitive::new("Hello", Point::new(10.0, 20.0))
        .style(TextStyle::default().font_size(12.0).letter_spacing(1.25));
    text.max_width = Some(100.0);
    text.bounds_height = Some(40.0);

    let scaled = Primitive::Text(text).transformed(&Transform2D::scale_uniform(2.0));
    let Primitive::Text(text) = scaled else {
        panic!("expected text primitive");
    };

    // C1 Phase 5(Text): `transformed` composes the transform field instead
    // of baking position/style. Local fields stay unchanged; world-space
    // values resolve via the transform.
    assert_eq!(text.position, Point::new(10.0, 20.0));
    assert_eq!(text.style.font_size, 12.0);
    assert_eq!(text.style.letter_spacing, 1.25);
    assert_eq!(text.max_width, Some(100.0));
    assert_eq!(text.bounds_height, Some(40.0));
    assert_eq!(text.transform, Transform2D::scale_uniform(2.0));
    assert_eq!(text.world_position(), Point::new(20.0, 40.0));
}

#[test]
fn test_path_primitive() {
    let path = PathPrimitive::closed(vec![
        Point::new(0.0, 0.0),
        Point::new(100.0, 0.0),
        Point::new(50.0, 100.0),
    ])
    .fill(Color::GREEN);

    assert!(path.is_visible());
    assert!(path.is_closed());
    assert!(matches!(
        path.commands.as_slice(),
        [
            PathCommand::MoveTo(_),
            PathCommand::LineTo(_),
            PathCommand::LineTo(_),
            PathCommand::Close
        ]
    ));
}

#[test]
fn test_group_primitive() {
    let mut group = GroupPrimitive::new();
    group.push(Primitive::filled_rect(
        Rect::from_xywh(0.0, 0.0, 50.0, 50.0),
        Color::RED,
    ));
    group.push(Primitive::filled_rect(
        Rect::from_xywh(50.0, 50.0, 50.0, 50.0),
        Color::BLUE,
    ));

    assert_eq!(group.len(), 2);
}

#[test]
fn test_primitive_bounds() {
    let rect = Primitive::filled_rect(Rect::from_xywh(10.0, 20.0, 100.0, 50.0), Color::RED);
    let bounds = rect.bounds().unwrap();
    assert_eq!(bounds.left(), 10.0);
    assert_eq!(bounds.top(), 20.0);
    assert_eq!(bounds.width(), 100.0);
    assert_eq!(bounds.height(), 50.0);
}

#[test]
fn test_primitive_from_conversions() {
    let rect = RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 10.0, 10.0));
    let _: Primitive = rect.into();

    let circle = CirclePrimitive::circle(Point::ZERO, 5.0);
    let _: Primitive = circle.into();

    let line = LinePrimitive::new(Point::ZERO, Point::new(10.0, 10.0), Stroke::NONE);
    let _: Primitive = line.into();
}

#[test]
fn primitive_opacity_multiplies_nested_paints() {
    let mut primitive = Primitive::group(vec![
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::WHITE),
        Primitive::line(
            Point::ZERO,
            Point::new(1.0, 1.0),
            Stroke::new(Color::rgba(255, 0, 0, 128), 1.0),
        ),
    ]);

    primitive.multiply_opacity(0.5);

    let Primitive::Group(group) = primitive else {
        panic!("expected group");
    };
    let Primitive::Rect(rect) = &group.primitives[0] else {
        panic!("expected rect");
    };
    let Primitive::Line(line) = &group.primitives[1] else {
        panic!("expected line");
    };
    assert_eq!(
        rect.fill,
        Some(Paint::Solid(Color::rgba(255, 255, 255, 127)))
    );
    assert_eq!(line.stroke.color, Color::rgba(255, 0, 0, 64));
}

#[test]
fn override_content_color_recolors_ink_preserving_alpha_and_skipping_gradients() {
    use crate::style::GradientStop;

    let gradient = Paint::linear(
        0.0,
        [
            GradientStop::new(0.0, Color::rgb(1, 2, 3)),
            GradientStop::new(1.0, Color::rgb(4, 5, 6)),
        ],
    );
    let mut primitive = Primitive::group(vec![
        Primitive::Text(TextPrimitive::new("Chip", Point::ZERO).color(Color::rgba(255, 0, 0, 128))),
        Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 4.0, 4.0),
            Color::rgba(10, 10, 10, 200),
        ),
        Primitive::line(
            Point::ZERO,
            Point::new(1.0, 1.0),
            Stroke::new(Color::rgba(0, 0, 255, 255), 1.0),
        ),
        Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 4.0, 4.0)).fill(gradient.clone()),
        ),
    ]);

    let ink = Color::rgb(0x8e, 0xc5, 0xff); // accent
    primitive.override_content_color(ink);

    let Primitive::Group(group) = primitive else {
        panic!("expected group");
    };
    let Primitive::Text(text) = &group.primitives[0] else {
        panic!("expected text");
    };
    // RGB swapped to the ink; the text's original alpha (128) is preserved.
    assert_eq!(text.style.color, ink.with_alpha(128));
    let Primitive::Rect(rect) = &group.primitives[1] else {
        panic!("expected solid rect");
    };
    assert_eq!(rect.fill, Some(Paint::Solid(ink.with_alpha(200))));
    let Primitive::Line(line) = &group.primitives[2] else {
        panic!("expected line");
    };
    assert_eq!(line.stroke.color, ink.with_alpha(255));
    let Primitive::Rect(grad_rect) = &group.primitives[3] else {
        panic!("expected gradient rect");
    };
    // Gradient fills carry no single ink color → left untouched.
    assert_eq!(grad_rect.fill, Some(gradient));
}

#[test]
fn blur_group_records_effect_and_radius() {
    let primitive = Primitive::blur_group(
        vec![Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            Color::RED,
        )],
        8.0,
    );
    let Primitive::Group(group) = primitive else {
        panic!("expected group");
    };
    assert_eq!(group.effect, Some(GroupEffect::Blur(8.0)));
    assert_eq!(group.primitives.len(), 1);
    assert!(group.clip.is_none());
}

#[test]
fn blur_group_bounds_outset_by_padding() {
    let primitive = Primitive::blur_group(
        vec![Primitive::filled_rect(
            Rect::from_xywh(10.0, 10.0, 20.0, 20.0),
            Color::RED,
        )],
        6.0,
    );
    let bounds = primitive.bounds().expect("blur group has bounds");
    // 6.0 padding on each side, so bounds outset to (4,4,32,32).
    assert_eq!(bounds.origin.x, 4.0);
    assert_eq!(bounds.origin.y, 4.0);
    assert_eq!(bounds.size.width, 32.0);
    assert_eq!(bounds.size.height, 32.0);
}

#[test]
fn group_effect_padding_is_clamped_to_max_blur_radius() {
    assert_eq!(
        GroupEffect::Blur(1000.0).padding(),
        GroupEffect::MAX_BLUR_RADIUS
    );
}

#[test]
fn transformed_blur_group_scales_radius() {
    let primitive = Primitive::blur_group(
        vec![Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            Color::RED,
        )],
        4.0,
    );
    let scaled = primitive.transformed(&Transform2D::scale_uniform(2.0));
    let Primitive::Group(group) = scaled else {
        panic!("expected group");
    };
    assert_eq!(group.effect, Some(GroupEffect::Blur(8.0)));
}

#[test]
fn opacity_propagates_into_blur_group_children() {
    let mut primitive = Primitive::blur_group(
        vec![Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            Color::WHITE,
        )],
        4.0,
    );
    primitive.multiply_opacity(0.5);
    let Primitive::Group(group) = primitive else {
        panic!("expected group");
    };
    let Primitive::Rect(rect) = &group.primitives[0] else {
        panic!("expected rect");
    };
    assert_eq!(
        rect.fill,
        Some(Paint::Solid(Color::rgba(255, 255, 255, 127)))
    );
    // Effect is preserved through opacity multiply.
    assert_eq!(group.effect, Some(GroupEffect::Blur(4.0)));
}

#[test]
fn shadow_primitive_visual_bounds_outset_by_blur_and_spread() {
    let s = ShadowPrimitive::new(
        Rect::from_xywh(10.0, 10.0, 20.0, 20.0),
        CornerRadii::all(4.0),
        Shadow::new(0.0, 0.0, 8.0, Color::BLACK).with_spread(2.0),
    );
    let bounds = s.visual_bounds();
    assert_eq!(bounds.left(), 0.0);
    assert_eq!(bounds.top(), 0.0);
    assert_eq!(bounds.right(), 40.0);
    assert_eq!(bounds.bottom(), 40.0);
}

#[test]
fn shadow_primitive_inset_visual_bounds_match_source_rect() {
    let bounds = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
    let s = ShadowPrimitive::new(
        bounds,
        CornerRadii::ZERO,
        Shadow::inset(0.0, 1.0, 4.0, Color::WHITE),
    );
    assert_eq!(s.visual_bounds(), bounds);
}

#[test]
fn shadow_primitive_visibility() {
    let visible = ShadowPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        CornerRadii::ZERO,
        Shadow::new(0.0, 4.0, 8.0, Color::BLACK),
    );
    assert!(visible.is_visible());

    let invisible = ShadowPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        CornerRadii::ZERO,
        Shadow::NONE,
    );
    assert!(!invisible.is_visible());
}

#[test]
fn primitive_shadow_bounds_route_through_visual_bounds() {
    let shadow = Primitive::Shadow(ShadowPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        CornerRadii::all(2.0),
        Shadow::ring(4.0, Color::BLACK),
    ));
    let bounds = shadow.bounds().expect("shadow has bounds");
    // ring(4) extends 4px outward in every direction.
    assert_eq!(bounds.left(), -4.0);
    assert_eq!(bounds.top(), -4.0);
    assert_eq!(bounds.right(), 14.0);
    assert_eq!(bounds.bottom(), 14.0);
}

#[test]
fn primitive_shadow_transforms_scale_geometry() {
    let shadow = Primitive::Shadow(ShadowPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        CornerRadii::all(4.0),
        Shadow::new(2.0, 4.0, 8.0, Color::BLACK).with_spread(1.0),
    ));
    let scaled = shadow.transformed(&Transform2D::scale_uniform(2.0));
    let Primitive::Shadow(s) = scaled else {
        panic!("expected shadow");
    };
    // C1 Phase 5(Shadow): `transformed` composes the transform field instead
    // of baking it into `bounds`. Local bounds stay (0, 0, 10, 10); world
    // bounds resolve to (0, 0, 20, 20) via `world_bounds()`. Shadow style
    // still scales — matches the old visual contract through `visual_bounds()`.
    assert_eq!(s.bounds.size.width, 10.0);
    assert_eq!(s.bounds.size.height, 10.0);
    let world = s.world_bounds();
    assert_eq!(world.size.width, 20.0);
    assert_eq!(world.size.height, 20.0);
    assert_eq!(s.shadow.offset_x, 4.0);
    assert_eq!(s.shadow.offset_y, 8.0);
    assert_eq!(s.shadow.blur_radius, 16.0);
    assert_eq!(s.shadow.spread_radius, 2.0);
}

#[test]
fn primitive_shadow_multiply_opacity_attenuates_color() {
    let mut shadow = Primitive::Shadow(ShadowPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        CornerRadii::ZERO,
        Shadow::new(0.0, 0.0, 0.0, Color::rgba(0, 0, 0, 200)).with_spread(1.0),
    ));
    shadow.multiply_opacity(0.5);
    let Primitive::Shadow(s) = shadow else {
        panic!("expected shadow");
    };
    assert_eq!(s.shadow.color.a, 100);
}

#[test]
fn vector_supersampling_policy_targets_small_artwork() {
    let policy = VectorSupersamplingPolicy::STATIC_ARTWORK;

    assert_eq!(policy.factor_for(1.0, Size::new(16.0, 16.0)), 3.0);
    assert_eq!(policy.factor_for(2.0, Size::new(16.0, 16.0)), 3.0);
    assert_eq!(policy.factor_for(1.0, Size::new(48.0, 48.0)), 3.0);
    assert_eq!(policy.factor_for(1.0, Size::new(64.0, 64.0)), 1.0);
}

#[test]
fn vector_supersampling_policy_targets_small_symbols() {
    let policy = VectorSupersamplingPolicy::SMALL_SYMBOLS;

    assert_eq!(policy.factor_for(1.0, Size::new(14.0, 14.0)), 3.0);
    assert_eq!(policy.factor_for(1.0, Size::new(20.0, 20.0)), 3.0);
    assert_eq!(policy.factor_for(1.0, Size::new(24.0, 24.0)), 3.0);
    assert_eq!(policy.factor_for(1.0, Size::new(28.0, 28.0)), 3.0);
    assert_eq!(policy.factor_for(2.0, Size::new(14.0, 14.0)), 3.0);
    assert_eq!(policy.factor_for(1.0, Size::new(64.0, 64.0)), 1.0);
}

#[test]
fn vector_supersampling_policy_skips_when_physical_edge_too_large() {
    let policy = VectorSupersamplingPolicy::SMALL_SYMBOLS;

    assert_eq!(policy.factor_for(2.0, Size::new(24.0, 24.0)), 1.0);
    assert_eq!(policy.factor_for(3.0, Size::new(14.0, 14.0)), 1.0);
}

#[test]
fn vector_supersampling_policy_rejects_invalid_scale() {
    let policy = VectorSupersamplingPolicy::SMALL_SYMBOLS;

    assert_eq!(policy.factor_for(0.0, Size::new(14.0, 14.0)), 1.0);
    assert_eq!(policy.factor_for(-1.0, Size::new(14.0, 14.0)), 1.0);
    assert_eq!(policy.factor_for(f32::NAN, Size::new(14.0, 14.0)), 1.0);
}

#[test]
fn image_primitive_damage_accounts_for_interpolation_padding() {
    let document =
        Arc::new(ImageDocument::from_bytes(16, 16, 1.0, vec![255; 16 * 16 * 4]).unwrap());
    let image = ImagePrimitive::new(document, Rect::from_xywh(10.0, 20.0, 16.0, 16.0));

    assert_eq!(
        image.damage_bounds(),
        Rect::from_xywh(9.0, 19.0, 18.0, 18.0)
    );
}

#[test]
fn static_graphic_primitive_tracks_document_id_bounds_fit_and_quality() {
    let document = Arc::new(
        GraphicDocument::from_svg(
            r##"<svg width="44" height="44" viewBox="0 0 44 44">
                <path d="M0 0H44V44H0Z" fill="#fff"/>
            </svg>"##,
            crate::graphic::GraphicIntent::Logo,
        )
        .unwrap(),
    );
    let graphic =
        StaticGraphicPrimitive::new(Arc::clone(&document), Rect::from_xywh(1.0, 2.0, 16.0, 16.0))
            .fit(GraphicFit::Cover)
            .quality(GraphicQuality::Artwork);
    let transformed = Primitive::from(graphic.clone())
        .transformed(&Transform2D::from_translation(Point::new(10.0, 20.0)));

    assert!(graphic.is_visible());
    assert_eq!(graphic.document.id(), document.id());
    assert_eq!(graphic.tint, None);
    let Primitive::StaticGraphic(transformed) = transformed else {
        panic!("expected static graphic");
    };
    // C1 Phase 5(StaticGraphic): `transformed` composes the transform field
    // instead of baking into `bounds`. Local bounds stay (1, 2, 16, 16);
    // world bounds resolve to (11, 22, 16, 16) via `world_bounds()`.
    assert_eq!(transformed.bounds, Rect::from_xywh(1.0, 2.0, 16.0, 16.0));
    assert_eq!(
        transformed.world_bounds(),
        Rect::from_xywh(11.0, 22.0, 16.0, 16.0)
    );
    assert_eq!(transformed.fit, GraphicFit::Cover);
    assert_eq!(transformed.quality, GraphicQuality::Artwork);
}

#[test]
fn static_graphic_primitive_carries_composite_tint_through_transform() {
    let document = Arc::new(
        GraphicDocument::from_svg(
            r##"<svg width="16" height="16" viewBox="0 0 16 16">
                <path d="M0 0H16V16H0Z" fill="#fff"/>
            </svg>"##,
            crate::graphic::GraphicIntent::Illustration,
        )
        .unwrap(),
    );
    let tint = Color::rgba(0, 128, 255, 200);
    let graphic =
        StaticGraphicPrimitive::new(document, Rect::from_xywh(0.0, 0.0, 16.0, 16.0)).tint(tint);
    let transformed = Primitive::from(graphic.clone())
        .transformed(&Transform2D::from_translation(Point::new(4.0, 8.0)));

    assert_eq!(graphic.tint, Some(tint));
    let Primitive::StaticGraphic(transformed) = transformed else {
        panic!("expected static graphic");
    };
    assert_eq!(transformed.tint, Some(tint));
}

#[test]
fn shadow_primitive_into_primitive_via_from() {
    let shadow_prim = ShadowPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        CornerRadii::ZERO,
        Shadow::ring(2.0, Color::BLACK),
    );
    let primitive: Primitive = shadow_prim.into();
    assert!(matches!(primitive, Primitive::Shadow(_)));
}

#[test]
fn backdrop_blur_primitive_clamps_radius() {
    let b = BackdropBlurPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        CornerRadii::ZERO,
        1000.0,
    );
    assert_eq!(b.radius, GroupEffect::MAX_BLUR_RADIUS);
}

#[test]
fn backdrop_blur_primitive_clamps_negative_to_zero() {
    let b = BackdropBlurPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        CornerRadii::ZERO,
        -5.0,
    );
    assert_eq!(b.radius, 0.0);
}

#[test]
fn backdrop_blur_visibility() {
    let visible = BackdropBlurPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        CornerRadii::ZERO,
        8.0,
    );
    assert!(visible.is_visible());

    let zero_radius = BackdropBlurPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        CornerRadii::ZERO,
        0.0,
    );
    assert!(!zero_radius.is_visible());

    let zero_size =
        BackdropBlurPrimitive::new(Rect::from_xywh(0.0, 0.0, 0.0, 10.0), CornerRadii::ZERO, 8.0);
    assert!(!zero_size.is_visible());
}

#[test]
fn backdrop_blur_bounds_match_source_rect() {
    let bounds = Rect::from_xywh(10.0, 10.0, 50.0, 50.0);
    let primitive = Primitive::BackdropBlur(BackdropBlurPrimitive::new(
        bounds,
        CornerRadii::all(8.0),
        8.0,
    ));
    assert_eq!(primitive.bounds(), Some(bounds));
}

#[test]
fn backdrop_blur_transforms_scale_radius_and_bounds() {
    let primitive = Primitive::BackdropBlur(BackdropBlurPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        CornerRadii::all(2.0),
        8.0,
    ));
    let scaled = primitive.transformed(&Transform2D::scale_uniform(2.0));
    let Primitive::BackdropBlur(b) = scaled else {
        panic!("expected backdrop blur");
    };
    // C1 Phase 5(BackdropBlur): `transformed` composes the transform field
    // instead of baking into `bounds`. Local bounds stay (0, 0, 10, 10);
    // world bounds resolve via `world_bounds()` to the scaled rect. Blur
    // radius still scales because it's a screen-pixel parameter.
    assert_eq!(b.bounds.size.width, 10.0);
    assert_eq!(b.world_bounds().size.width, 20.0);
    assert_eq!(b.radius, 16.0);
}

#[test]
fn backdrop_blur_opacity_is_no_op() {
    let mut primitive = Primitive::BackdropBlur(BackdropBlurPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        CornerRadii::ZERO,
        8.0,
    ));
    primitive.multiply_opacity(0.5);
    let Primitive::BackdropBlur(b) = primitive else {
        panic!("expected backdrop blur");
    };
    assert_eq!(b.radius, 8.0);
}

#[test]
fn drawing_group_records_hash_in_effect() {
    let primitive = Primitive::drawing_group(
        vec![Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            Color::WHITE,
        )],
        0xABCD_1234,
    );
    let Primitive::Group(group) = primitive else {
        panic!("expected group");
    };
    assert!(matches!(
        group.effect,
        Some(GroupEffect::DrawingGroup {
            content_hash: 0xABCD_1234
        })
    ));
}

#[test]
fn structural_hash_stable_for_identical_inputs() {
    let a = vec![Primitive::filled_rect(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        Color::WHITE,
    )];
    let b = vec![Primitive::filled_rect(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        Color::WHITE,
    )];
    assert_eq!(
        structural_hash_primitives(&a),
        structural_hash_primitives(&b)
    );
}

#[test]
fn structural_hash_diverges_with_color_change() {
    let a = vec![Primitive::filled_rect(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        Color::WHITE,
    )];
    let b = vec![Primitive::filled_rect(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        Color::RED,
    )];
    assert_ne!(
        structural_hash_primitives(&a),
        structural_hash_primitives(&b)
    );
}

#[test]
fn structural_hash_diverges_with_geometry_change() {
    let a = vec![Primitive::filled_rect(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        Color::WHITE,
    )];
    let b = vec![Primitive::filled_rect(
        Rect::from_xywh(0.0, 0.0, 11.0, 10.0),
        Color::WHITE,
    )];
    assert_ne!(
        structural_hash_primitives(&a),
        structural_hash_primitives(&b)
    );
}

// ---------- E7: content-hash integrity ----------
//
// The `DrawingGroup` contract is "same hash ⟹ same pixels at the same
// physical size". Each test below pins one class of violation: missing
// presence bits on Option fields, discarded effect payloads, unhashed
// per-primitive transforms, allocation-address (in)stability, unhashed
// style fields, and allocation-free hashing.

/// Option-field presence bits: under the pre-E7 encoding,
/// `max_width: Some(50.0), bounds_height: None` and
/// `max_width: None, bounds_height: Some(50.0)` produced byte-identical
/// hasher input (one bare f32 write either way) — a guaranteed
/// collision between two layouts that wrap/align text differently.
#[test]
fn structural_hash_text_option_field_swap_must_differ() {
    let mut a = TextPrimitive::new("hello", Point::new(0.0, 0.0));
    a.max_width = Some(50.0);
    a.bounds_height = None;
    let mut b = TextPrimitive::new("hello", Point::new(0.0, 0.0));
    b.max_width = None;
    b.bounds_height = Some(50.0);
    assert_ne!(
        structural_hash_primitives(&[Primitive::Text(a)]),
        structural_hash_primitives(&[Primitive::Text(b)]),
        "swapping a value between two Option fields must change the hash \
         (presence bits)"
    );
}

/// Group clip presence: `Some(rect)` vs `None` must never collide.
#[test]
fn structural_hash_group_clip_some_vs_none_must_differ() {
    let children = vec![Primitive::filled_rect(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        Color::WHITE,
    )];
    let clipped = Primitive::Group(
        GroupPrimitive::with_primitives(children.clone()).clip(Rect::from_xywh(0.0, 0.0, 5.0, 5.0)),
    );
    let unclipped = Primitive::Group(GroupPrimitive::with_primitives(children));
    assert_ne!(
        structural_hash_primitives(std::slice::from_ref(&clipped)),
        structural_hash_primitives(std::slice::from_ref(&unclipped)),
        "clip Some→None transition must change the hash"
    );
}

/// Per-primitive transforms: post-C1, world position/scale live in
/// `transform` — two identical-local primitives at different world
/// positions are different pixels and must hash differently.
#[test]
fn structural_hash_includes_per_primitive_transform() {
    let local = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
    let at_origin = Primitive::Rect(RectPrimitive::new(local).fill(Color::WHITE));
    let translated = Primitive::Rect(
        RectPrimitive::new(local)
            .fill(Color::WHITE)
            .transform(Transform2D::translate(10.0, 0.0)),
    );
    assert_ne!(
        structural_hash_primitives(std::slice::from_ref(&at_origin)),
        structural_hash_primitives(std::slice::from_ref(&translated)),
        "identical-local primitives at different world transforms must not collide"
    );

    let scaled = Primitive::Rect(
        RectPrimitive::new(local)
            .fill(Color::WHITE)
            .transform(Transform2D::scale_uniform(2.0)),
    );
    assert_ne!(
        structural_hash_primitives(std::slice::from_ref(&at_origin)),
        structural_hash_primitives(std::slice::from_ref(&scaled)),
        "identity vs scale transform must not collide"
    );
}

/// Layout identity must be structural, not an allocation address. Two
/// independently-registered copies of the same schema produce equal
/// layouts at different heap addresses; the pre-E7 `Arc::as_ptr` hash
/// made logically-identical shader primitives hash differently (cache
/// miss storms), and made hashes depend on allocator behavior (an
/// address reused by a *different* layout would silently collide).
#[test]
fn structural_hash_shader_layout_identity_is_structural() {
    use crate::render::shader_registry::{
        ShaderRegistry, ShaderSchema, ShaderSource, UniformField, UniformKind,
    };
    let schema = || {
        ShaderSchema::paint()
            .with(UniformField::new("time", UniformKind::Float))
            .with(UniformField::new("_pad", UniformKind::Pad(4)))
            .with(UniformField::new("size", UniformKind::Vec2))
    };
    let mut reg_a = ShaderRegistry::new();
    let mut reg_b = ShaderRegistry::new();
    let id_a = reg_a.register("paint", ShaderSource::Wgsl(""), schema());
    let id_b = reg_b.register("paint", ShaderSource::Wgsl(""), schema());
    assert_eq!(id_a, id_b, "fresh registries must mint the same first id");

    let mut u_a = ShaderUniforms::new(Arc::clone(&reg_a.lookup(id_a).layout));
    let mut u_b = ShaderUniforms::new(Arc::clone(&reg_b.lookup(id_b).layout));
    u_a.set_float("time", 0.5);
    u_b.set_float("time", 0.5);

    let bounds = Rect::from_xywh(0.0, 0.0, 50.0, 50.0);
    let pa = Primitive::shader(bounds, id_a, u_a);
    let pb = Primitive::shader(bounds, id_b, u_b);
    assert_eq!(
        structural_hash_primitives(std::slice::from_ref(&pa)),
        structural_hash_primitives(std::slice::from_ref(&pb)),
        "logically-identical layouts at different heap addresses must hash equal"
    );
}

/// `VectorSupersample` payload participates: two policies with
/// different factors render at different offscreen resolutions.
#[test]
fn structural_hash_distinguishes_supersample_policies() {
    let children = vec![Primitive::filled_rect(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        Color::WHITE,
    )];
    let a = Primitive::Group(GroupPrimitive::with_primitives(children.clone()).effect(
        GroupEffect::VectorSupersample(VectorSupersamplingPolicy::STATIC_ARTWORK),
    ));
    let b = Primitive::Group(GroupPrimitive::with_primitives(children).effect(
        GroupEffect::VectorSupersample(VectorSupersamplingPolicy::SMALL_SYMBOLS),
    ));
    assert_ne!(
        structural_hash_primitives(std::slice::from_ref(&a)),
        structural_hash_primitives(std::slice::from_ref(&b)),
        "supersample policy payload must participate in the hash"
    );
}

/// Line dash: presence bit plus the full pattern (including the
/// animation `offset`, which shifts dashes on screen).
#[test]
fn structural_hash_line_dash_presence_and_offset() {
    let stroke = Stroke::new(Color::WHITE, 2.0);
    let base = LinePrimitive::new(Point::new(0.0, 0.0), Point::new(10.0, 0.0), stroke);
    let mut dashed = base.clone();
    dashed.dash = Some(DashPattern {
        dash: 4.0,
        gap: 2.0,
        offset: 0.0,
    });
    let mut shifted = base.clone();
    shifted.dash = Some(DashPattern {
        dash: 4.0,
        gap: 2.0,
        offset: 3.0,
    });
    assert_ne!(
        structural_hash_primitives(&[Primitive::Line(base.clone())]),
        structural_hash_primitives(&[Primitive::Line(dashed.clone())]),
        "dash Some vs None must differ"
    );
    assert_ne!(
        structural_hash_primitives(&[Primitive::Line(dashed)]),
        structural_hash_primitives(&[Primitive::Line(shifted)]),
        "dash offset moves pixels and must participate in the hash"
    );
}

/// Path stroke style: caps/joins/miter change rendered pixels and must
/// participate (the pre-E7 stroke hash covered only color + width).
#[test]
fn structural_hash_path_stroke_cap_must_differ() {
    use crate::style::LineCap;
    let commands = vec![
        PathCommand::MoveTo(Point::new(0.0, 0.0)),
        PathCommand::LineTo(Point::new(10.0, 0.0)),
    ];
    let mut stroke_butt = Stroke::new(Color::WHITE, 4.0);
    stroke_butt.line_cap = LineCap::Butt;
    let mut stroke_round = Stroke::new(Color::WHITE, 4.0);
    stroke_round.line_cap = LineCap::Round;
    let a = Primitive::Path(PathPrimitive::new(commands.clone()).stroke(stroke_butt));
    let b = Primitive::Path(PathPrimitive::new(commands).stroke(stroke_round));
    assert_ne!(
        structural_hash_primitives(std::slice::from_ref(&a)),
        structural_hash_primitives(std::slice::from_ref(&b)),
        "stroke line_cap changes pixels and must participate in the hash"
    );
}

/// Text style fields beyond size/color/family change glyph rendering:
/// weight is the cheapest witness.
#[test]
fn structural_hash_text_weight_must_differ() {
    use crate::style::FontWeight;
    let normal = TextPrimitive::new("hello", Point::new(0.0, 0.0));
    let bold_style = TextStyle {
        weight: FontWeight::Bold,
        ..TextStyle::default()
    };
    let mut bold = TextPrimitive::new("hello", Point::new(0.0, 0.0));
    bold.style = Arc::new(bold_style);
    assert_ne!(
        structural_hash_primitives(&[Primitive::Text(normal)]),
        structural_hash_primitives(&[Primitive::Text(bold)]),
        "font weight changes pixels and must participate in the hash"
    );
}

/// Gradient paints hash numerically (stop offsets/colors), never via
/// Debug formatting — pin the discrimination contract.
#[test]
fn structural_hash_gradient_stops_must_differ() {
    use crate::style::GradientStop;
    let paint_a = Paint::linear(
        0.0,
        [
            GradientStop::new(0.0, Color::WHITE),
            GradientStop::new(1.0, Color::BLACK),
        ],
    );
    let paint_b = Paint::linear(
        0.0,
        [
            GradientStop::new(0.0, Color::WHITE),
            GradientStop::new(1.0, Color::RED),
        ],
    );
    let a =
        Primitive::Rect(RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 10.0, 10.0)).fill(paint_a));
    let b =
        Primitive::Rect(RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 10.0, 10.0)).fill(paint_b));
    assert_ne!(
        structural_hash_primitives(std::slice::from_ref(&a)),
        structural_hash_primitives(std::slice::from_ref(&b)),
        "gradient stop colors must participate in the hash"
    );
}

/// Hashing runs inside `with_drawing_group` on the UI thread every
/// frame — it must not allocate. The pre-E7 encoder formatted every
/// `Paint` and every `PathCommand` through `format!("{:?}")`, one
/// String per paint/command per frame.
///
/// Live guard: kui's lib-test binary installs the counting allocator
/// (`lib.rs`, audit E7) and the delta below is thread-local, so a
/// single reintroduced allocation in any hash arm fails this test
/// deterministically under the parallel runner.
#[test]
fn structural_hash_is_alloc_free_for_path_and_gradient_heavy_groups() {
    use crate::alloc_counter::AllocSnapshot;
    use crate::style::GradientStop;
    let mut prims: Vec<Primitive> = Vec::new();
    for i in 0..16 {
        let commands = vec![
            PathCommand::MoveTo(Point::new(0.0, i as f32)),
            PathCommand::LineTo(Point::new(10.0, i as f32)),
            PathCommand::QuadTo(Point::new(12.0, i as f32), Point::new(14.0, i as f32)),
            PathCommand::CubicTo(
                Point::new(15.0, i as f32),
                Point::new(16.0, i as f32),
                Point::new(17.0, i as f32),
            ),
            PathCommand::Close,
        ];
        prims.push(Primitive::Path(
            PathPrimitive::new(commands)
                .fill(Color::WHITE)
                .stroke(Stroke::new(Color::BLACK, 1.0)),
        ));
        prims.push(Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(0.0, i as f32 * 4.0, 20.0, 4.0)).fill(
                Paint::linear(
                    0.5,
                    [
                        GradientStop::new(0.0, Color::WHITE),
                        GradientStop::new(1.0, Color::BLACK),
                    ],
                ),
            ),
        ));
    }
    let group = vec![Primitive::Group(GroupPrimitive::with_primitives(prims))];

    // Warm anything lazily initialised by the first call.
    let first = structural_hash_primitives(&group);

    let before = AllocSnapshot::current_thread();
    let second = structural_hash_primitives(&group);
    let delta = AllocSnapshot::current_thread().delta_since(before);

    assert_eq!(first, second, "hash must be deterministic");
    assert_eq!(
        delta.allocs, 0,
        "structural hashing must be allocation-free; got {} alloc(s) \
         hashing a path/gradient-heavy group",
        delta.allocs
    );
}

#[test]
fn drawing_group_padding_is_zero() {
    assert_eq!(
        GroupEffect::DrawingGroup {
            content_hash: 0x1234
        }
        .padding(),
        0.0
    );
}

#[test]
fn transformed_drawing_group_preserves_hash() {
    let primitive = Primitive::drawing_group(
        vec![Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            Color::WHITE,
        )],
        0xDEAD_BEEF,
    );
    let scaled = primitive.transformed(&Transform2D::scale_uniform(2.0));
    let Primitive::Group(group) = scaled else {
        panic!("expected group");
    };
    assert_eq!(
        group.effect,
        Some(GroupEffect::DrawingGroup {
            content_hash: 0xDEAD_BEEF
        })
    );
}

// ---------- `pre_transformed` composes on the parent side (audit J10) ----------
//
// These pin `ComposeSide::Parent => transform.then(stored)`. The fixture
// pair (inner scale(2), outer translate(10, 0)) is deliberately
// NON-commuting: a translate-then-translate fixture cannot tell the fold
// direction apart. Ported from the deleted scene IR's
// `scene_composes_nested_layer_transforms` and
// `scene_composes_nested_clip_with_non_commuting_transforms`.

/// Folding an outer transform onto an already-transformed child must wrap
/// it: world = outer ∘ inner, so the unit-origin rect lands at x = 10.
/// The local-side `transformed` slots the outer transform underneath the
/// inner one instead (world = inner ∘ outer, x = 20).
#[test]
fn pre_transformed_composes_outer_after_inner() {
    let rect = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::WHITE);
    let inner = Transform2D::scale(2.0, 2.0);
    let outer = Transform2D::translate(10.0, 0.0);

    let Primitive::Rect(parent_side) = rect.pre_transformed(&inner).pre_transformed(&outer) else {
        panic!("expected a rect");
    };
    assert_eq!(
        parent_side.world_bounds(),
        Rect::from_xywh(10.0, 0.0, 20.0, 20.0),
        "pre_transformed must compose outer ∘ inner"
    );

    let Primitive::Rect(local_side) = rect.transformed(&inner).transformed(&outer) else {
        panic!("expected a rect");
    };
    assert_eq!(
        local_side.world_bounds(),
        Rect::from_xywh(20.0, 0.0, 20.0, 20.0),
        "transformed composes inner ∘ outer, the other side"
    );
}

/// The clip fold must agree with the geometry fold under a non-commuting
/// pair: an inner-local clip maps through outer ∘ inner exactly like the
/// children it clips.
#[test]
fn pre_transformed_composes_clip_and_children_on_the_same_side() {
    let inner = Transform2D::scale(2.0, 2.0);
    let outer = Transform2D::translate(10.0, 0.0);
    let child = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::WHITE)
        .pre_transformed(&inner);
    let group = Primitive::clipped_group(
        vec![child],
        inner.transform_rect(Rect::from_xywh(0.0, 0.0, 5.0, 5.0)),
    );

    let Primitive::Group(group) = group.pre_transformed(&outer) else {
        panic!("expected a clipped group");
    };
    assert_eq!(
        group.clip,
        Some(Rect::from_xywh(10.0, 0.0, 10.0, 10.0)),
        "the inner clip maps through outer ∘ inner"
    );
    let [Primitive::Rect(rect)] = group.primitives.as_slice() else {
        panic!("expected one rect inside the clipped group");
    };
    assert_eq!(
        rect.world_bounds(),
        Rect::from_xywh(10.0, 0.0, 20.0, 20.0),
        "clipped children compose on the same side as the clip"
    );
}

#[test]
fn backdrop_blur_into_primitive_via_from() {
    let b = BackdropBlurPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        CornerRadii::ZERO,
        4.0,
    );
    let p: Primitive = b.into();
    assert!(matches!(p, Primitive::BackdropBlur(_)));
}

// ---------- Phase B.5.1: `Primitive::is_opaque` ----------
//
// Conservative classifier: a `true` result must guarantee every
// covered pixel is fully opaque. The depth-buffer opaque-reject path
// (B.5.4) relies on this to pick the `Src` blend + depth-write pipeline
// variant for batches whose primitives are all classified opaque. False
// negatives lose an early-Z opportunity; false positives produce visible
// artifacts.

#[test]
fn opacity_solid_rect_alpha_255_no_corner_radius_is_opaque() {
    let p = Primitive::Rect(
        RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 50.0, 50.0)).fill(Color::rgba(255, 0, 0, 255)),
    );
    assert!(p.is_opaque());
}

#[test]
fn opacity_rect_alpha_lt_255_is_not_opaque() {
    let p = Primitive::Rect(
        RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 50.0, 50.0)).fill(Color::rgba(255, 0, 0, 128)),
    );
    assert!(!p.is_opaque());
}

#[test]
fn opacity_rounded_rect_is_not_opaque_even_if_solid() {
    let p = Primitive::Rect(
        RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 50.0, 50.0))
            .fill(Color::rgba(255, 0, 0, 255))
            .corner_radius(8.0),
    );
    assert!(!p.is_opaque());
}

#[test]
fn opacity_rect_with_translucent_stroke_is_not_opaque() {
    let p = Primitive::Rect(
        RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 50.0, 50.0))
            .fill(Color::rgba(255, 0, 0, 255))
            .stroke(Stroke::new(Color::rgba(0, 0, 0, 128), 2.0)),
    );
    assert!(!p.is_opaque());
}

#[test]
fn opacity_rect_with_opaque_stroke_is_opaque() {
    let p = Primitive::Rect(
        RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 50.0, 50.0))
            .fill(Color::rgba(255, 0, 0, 255))
            .stroke(Stroke::new(Color::rgba(0, 0, 0, 255), 2.0)),
    );
    assert!(p.is_opaque());
}

#[test]
fn opacity_rect_with_gradient_fill_is_not_opaque() {
    // Gradients may include transparent stops; classified conservatively
    // as non-opaque regardless of stop colors.
    let p = Primitive::Rect(
        RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 50.0, 50.0)).fill(Paint::linear(
            0.0,
            [
                crate::style::GradientStop::new(0.0, Color::rgba(255, 0, 0, 255)),
                crate::style::GradientStop::new(1.0, Color::rgba(0, 0, 255, 255)),
            ],
        )),
    );
    assert!(!p.is_opaque());
}

#[test]
fn opacity_rect_with_no_fill_is_not_opaque() {
    let p = Primitive::Rect(RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 50.0, 50.0)));
    assert!(!p.is_opaque());
}

#[test]
fn opacity_circle_is_never_opaque() {
    let p = Primitive::Circle(
        CirclePrimitive::circle(Point::new(50.0, 50.0), 20.0).fill(Color::rgba(255, 0, 0, 255)),
    );
    assert!(!p.is_opaque());
}

#[test]
fn opacity_line_is_never_opaque() {
    let p = Primitive::Line(LinePrimitive::new(
        Point::new(0.0, 0.0),
        Point::new(100.0, 0.0),
        Stroke::new(Color::rgba(0, 0, 0, 255), 2.0),
    ));
    assert!(!p.is_opaque());
}

#[test]
fn opacity_text_is_never_opaque() {
    let p = Primitive::Text(TextPrimitive::new("hello", Point::new(0.0, 0.0)));
    assert!(!p.is_opaque());
}

#[test]
fn opacity_path_is_never_opaque() {
    let p = Primitive::Path(
        PathPrimitive::new(vec![
            PathCommand::MoveTo(Point::new(0.0, 0.0)),
            PathCommand::LineTo(Point::new(10.0, 0.0)),
            PathCommand::LineTo(Point::new(10.0, 10.0)),
        ])
        .fill(Color::rgba(255, 0, 0, 255)),
    );
    assert!(!p.is_opaque());
}

#[test]
fn opacity_shadow_is_never_opaque() {
    let shadow = Shadow {
        offset_x: 0.0,
        offset_y: 0.0,
        blur_radius: 4.0,
        spread_radius: 0.0,
        color: Color::rgba(0, 0, 0, 255),
        inset: false,
    };
    let p = Primitive::Shadow(ShadowPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 50.0, 50.0),
        CornerRadii::ZERO,
        shadow,
    ));
    assert!(!p.is_opaque());
}

#[test]
fn opacity_static_graphic_is_never_opaque() {
    let doc = Arc::new(
        GraphicDocument::from_svg(
            r##"<svg width="16" height="16" viewBox="0 0 16 16"><path d="M0 0H16V16H0Z" fill="#fff"/></svg>"##,
            crate::graphic::GraphicIntent::Logo,
        )
        .unwrap(),
    );
    let p = Primitive::StaticGraphic(StaticGraphicPrimitive::new(
        doc,
        Rect::from_xywh(0.0, 0.0, 50.0, 50.0),
    ));
    assert!(!p.is_opaque());
}

#[test]
fn opacity_backdrop_blur_is_never_opaque() {
    let p = Primitive::BackdropBlur(BackdropBlurPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 50.0, 50.0),
        CornerRadii::ZERO,
        8.0,
    ));
    assert!(!p.is_opaque());
}

#[test]
fn opacity_image_is_conservatively_not_opaque() {
    // Without a `has_alpha_channel` signal on `ImageDocument`, every
    // image is conservatively classified as not opaque.
    let doc = Arc::new(ImageDocument::from_bytes(8, 8, 1.0, vec![255_u8; 8 * 8 * 4]).unwrap());
    let p = Primitive::Image(ImagePrimitive::new(
        doc,
        Rect::from_xywh(0.0, 0.0, 50.0, 50.0),
    ));
    assert!(!p.is_opaque());
}

#[test]
fn opacity_group_with_all_opaque_children_no_clip_no_effect_is_opaque() {
    let p = Primitive::Group(GroupPrimitive::with_primitives(vec![
        Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 50.0, 50.0))
                .fill(Color::rgba(255, 0, 0, 255)),
        ),
        Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(50.0, 0.0, 50.0, 50.0))
                .fill(Color::rgba(0, 255, 0, 255)),
        ),
    ]));
    assert!(p.is_opaque());
}

#[test]
fn opacity_group_with_one_translucent_child_is_not_opaque() {
    let p = Primitive::Group(GroupPrimitive::with_primitives(vec![
        Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 50.0, 50.0))
                .fill(Color::rgba(255, 0, 0, 255)),
        ),
        // Translucent — group is non-opaque.
        Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(50.0, 0.0, 50.0, 50.0))
                .fill(Color::rgba(0, 255, 0, 128)),
        ),
    ]));
    assert!(!p.is_opaque());
}

#[test]
fn opacity_group_with_all_opaque_children_plus_clip_is_not_opaque() {
    // The clip masks out pixels outside the clip rect — would-be
    // covered pixels at the group's full footprint aren't actually
    // opaque, so the group as a whole is not opaque.
    let p = Primitive::Group(
        GroupPrimitive::with_primitives(vec![Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 50.0, 50.0))
                .fill(Color::rgba(255, 0, 0, 255)),
        )])
        .clip(Rect::from_xywh(10.0, 10.0, 20.0, 20.0)),
    );
    assert!(!p.is_opaque());
}

#[test]
fn opacity_empty_group_is_not_opaque() {
    let p = Primitive::Group(GroupPrimitive::new());
    assert!(!p.is_opaque());
}

#[test]
fn opacity_group_with_effect_is_not_opaque() {
    // Even a blur of an opaque rect produces a fringe of partially
    // covered pixels at the blur radius. Conservatively not opaque.
    let p = Primitive::Group(
        GroupPrimitive::with_primitives(vec![Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 50.0, 50.0))
                .fill(Color::rgba(255, 0, 0, 255)),
        )])
        .effect(GroupEffect::Blur(4.0)),
    );
    assert!(!p.is_opaque());
}

#[test]
fn opacity_nested_group_propagates() {
    // Outer group has one child: an inner group of two opaque rects.
    // No clip, no effect at either level. Should be opaque.
    let inner = Primitive::Group(GroupPrimitive::with_primitives(vec![
        Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 50.0, 50.0))
                .fill(Color::rgba(255, 0, 0, 255)),
        ),
        Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(50.0, 0.0, 50.0, 50.0))
                .fill(Color::rgba(0, 255, 0, 255)),
        ),
    ]));
    let outer = Primitive::Group(GroupPrimitive::with_primitives(vec![inner]));
    assert!(outer.is_opaque());
}

#[test]
fn opacity_nested_group_with_inner_clip_is_not_opaque() {
    let inner = Primitive::Group(
        GroupPrimitive::with_primitives(vec![Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 50.0, 50.0))
                .fill(Color::rgba(255, 0, 0, 255)),
        )])
        .clip(Rect::from_xywh(10.0, 10.0, 20.0, 20.0)),
    );
    let outer = Primitive::Group(GroupPrimitive::with_primitives(vec![inner]));
    assert!(!outer.is_opaque());
}
