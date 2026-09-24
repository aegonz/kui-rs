//! Tessellation tests for vector paths (fills, strokes, density policy,
//! AA scratch pool).

use super::support::*;

#[test]
fn vector_policy_uses_stricter_curve_tolerance_at_standard_and_retina_density() {
    let standard = VectorRasterizationPolicy::for_scale_factor(1.0);
    let retina = VectorRasterizationPolicy::for_scale_factor(2.0);
    let invalid = VectorRasterizationPolicy::for_scale_factor(f32::NAN);

    assert!(standard.tolerance < FillOptions::DEFAULT_TOLERANCE);
    assert!(retina.tolerance < FillOptions::DEFAULT_TOLERANCE);
    assert!(standard.tolerance < retina.tolerance);
    assert_eq!(standard.edge_feathering, FEATHERING);
    assert_eq!(retina.edge_feathering, FEATHERING);
    assert_eq!(
        invalid.tolerance,
        VectorRasterizationPolicy::HIGH_DENSITY_TOLERANCE
    );

    let fill_options = UnifiedRenderer::lyon_fill_options(FillRule::EvenOdd, standard);
    let stroke_options =
        UnifiedRenderer::lyon_stroke_options(&Stroke::new(Color::BLACK, 1.25), 2.0, retina);
    assert_eq!(fill_options.tolerance, standard.tolerance);
    assert_eq!(stroke_options.tolerance, retina.tolerance);
}

#[test]
fn density_policy_increases_curved_svg_detail_over_default_lyon_tolerance() {
    let paths = path_primitives_from_svg(CURVED_FILL_AND_STROKE_SVG);
    let fill_path = paths
        .iter()
        .find(|path| path.fill.is_some())
        .expect("fixture should include a filled curved path");

    for scale_factor in [1.0, 2.0] {
        let policy = VectorRasterizationPolicy::for_scale_factor(scale_factor);
        let default_count =
            fill_vertex_count_at_tolerance(fill_path, scale_factor, FillOptions::DEFAULT_TOLERANCE);
        let policy_count =
            fill_vertex_count_at_tolerance(fill_path, scale_factor, policy.tolerance);

        assert!(
            policy_count > default_count,
            "scale factor {scale_factor} should flatten curved SVG paths with more detail",
        );
    }
}

#[test]
fn tessellates_cubic_and_quadratic_fills() {
    let path = PathPrimitive::new(vec![
        PathCommand::MoveTo(Point::new(0.0, 0.0)),
        PathCommand::CubicTo(
            Point::new(10.0, 0.0),
            Point::new(10.0, 10.0),
            Point::new(20.0, 10.0),
        ),
        PathCommand::QuadTo(Point::new(10.0, 20.0), Point::new(0.0, 10.0)),
        PathCommand::Close,
    ])
    .fill(Color::RED);

    let (vertices, indices) = tessellate(&path);

    assert!(!vertices.is_empty());
    assert!(!indices.is_empty());
    assert!(has_edge_coverage_band(&vertices));
}

#[test]
fn tessellates_concave_fill() {
    let path = PathPrimitive::closed(vec![
        Point::new(0.0, 0.0),
        Point::new(20.0, 0.0),
        Point::new(20.0, 20.0),
        Point::new(10.0, 8.0),
        Point::new(0.0, 20.0),
    ])
    .fill(Color::GREEN);

    let (vertices, indices) = tessellate(&path);

    assert!(vertices.len() >= 5);
    assert!(indices.len() >= 9);
    assert!(has_edge_coverage_band(&vertices));
}

#[test]
fn tessellates_even_odd_hole() {
    let path = PathPrimitive::new(vec![
        PathCommand::MoveTo(Point::new(0.0, 0.0)),
        PathCommand::LineTo(Point::new(30.0, 0.0)),
        PathCommand::LineTo(Point::new(30.0, 30.0)),
        PathCommand::LineTo(Point::new(0.0, 30.0)),
        PathCommand::Close,
        PathCommand::MoveTo(Point::new(10.0, 10.0)),
        PathCommand::LineTo(Point::new(20.0, 10.0)),
        PathCommand::LineTo(Point::new(20.0, 20.0)),
        PathCommand::LineTo(Point::new(10.0, 20.0)),
        PathCommand::Close,
    ])
    .fill_rule(FillRule::EvenOdd)
    .fill(Color::BLUE);

    let (vertices, indices) = tessellate(&path);

    assert!(!vertices.is_empty());
    assert!(!indices.is_empty());
    assert!(
        transparent_vertex_count(&vertices) >= 16,
        "outer and inner fill boundaries should both receive transparent AA edge vertices",
    );
}

#[test]
fn aa_scratch_pool_retains_capacity_across_path_tessellations() {
    // Drive several non-trivial fills back-to-back. The thread-local AA
    // scratch must end empty after each call and grow capacity to fit
    // the largest call seen so far. A regression that swapped the
    // pooled vec out for a fresh allocation would leave capacity == 0
    // here.
    let path = PathPrimitive::closed(vec![
        Point::new(0.0, 0.0),
        Point::new(40.0, 0.0),
        Point::new(40.0, 40.0),
        Point::new(20.0, 20.0),
        Point::new(0.0, 40.0),
    ])
    .fill(Color::GREEN);

    for _ in 0..3 {
        let (_v, _i) = tessellate(&path);
    }

    AA_SCRATCH.with(|cell| {
        let scratch = cell.borrow();
        let (aa_vertices, aa_indices) = &*scratch;
        assert!(aa_vertices.is_empty());
        assert!(aa_indices.is_empty());
        assert!(
            aa_vertices.capacity() > 0,
            "AA vertex pool should retain capacity across calls",
        );
        assert!(
            aa_indices.capacity() > 0,
            "AA index pool should retain capacity across calls",
        );
    });
}

#[test]
fn tessellates_stroke_caps_and_joins() {
    let path = PathPrimitive::open(vec![
        Point::new(0.0, 0.0),
        Point::new(10.0, 10.0),
        Point::new(20.0, 0.0),
    ])
    .stroke(
        Stroke::new(Color::BLACK, 4.0)
            .with_line_cap(LineCap::Round)
            .with_line_join(LineJoin::Round),
    );

    let (vertices, indices) = tessellate(&path);

    assert!(!vertices.is_empty());
    assert!(!indices.is_empty());
    assert!(has_edge_coverage_band(&vertices));
}

#[test]
fn bootstrap_eye_icons_emit_edge_coverage_at_common_sizes() {
    for svg in [BOOTSTRAP_EYE_FILL_SVG, BOOTSTRAP_EYE_SLASH_FILL_SVG] {
        let icon = IconDocument::from_svg(svg).unwrap();
        for icon_size in [12.0, 14.0, 16.0, 18.0, 20.0] {
            for scale_factor in [1.0, 2.0] {
                let transform = Transform2D::scale_uniform(icon_size / icon.size().width.max(1.0));
                let primitives = icon
                    .primitives_for_variant(None, IconPalette::monochrome(Color::BLACK))
                    .unwrap();
                let mut path_count = 0;

                for primitive in primitives {
                    let Primitive::Path(path) = primitive else {
                        continue;
                    };

                    path_count += 1;
                    let path = path.transformed(&transform);
                    let (vertices, indices) = tessellate_at_scale(&path, scale_factor);

                    assert!(
                        !indices.is_empty(),
                        "Bootstrap icon path should tessellate at {icon_size}px/{scale_factor}x",
                    );
                    assert!(
                        has_edge_coverage_band(&vertices),
                        "Bootstrap icon path should emit AA coverage at {icon_size}px/{scale_factor}x",
                    );
                }

                assert_eq!(path_count, 2);
            }
        }
    }
}

#[test]
fn curved_svg_fixture_emits_edge_coverage_at_standard_and_retina_density() {
    let paths = path_primitives_from_svg(CURVED_FILL_AND_STROKE_SVG);
    assert_eq!(paths.len(), 2);

    for scale_factor in [1.0, 2.0] {
        for path in &paths {
            let (vertices, indices) = tessellate_at_scale(path, scale_factor);
            assert!(
                !indices.is_empty(),
                "curved SVG path should tessellate at {scale_factor}x",
            );
            assert!(
                has_edge_coverage_band(&vertices),
                "curved SVG path should emit AA edge coverage at {scale_factor}x",
            );
        }
    }
}

#[test]
fn skips_empty_or_invisible_paths() {
    let empty =
        PathPrimitive::new(vec![PathCommand::MoveTo(Point::new(0.0, 0.0))]).fill(Color::BLACK);
    let invisible = PathPrimitive::open(vec![Point::new(0.0, 0.0), Point::new(1.0, 1.0)])
        .fill(Color::TRANSPARENT);

    let (empty_vertices, empty_indices) = tessellate(&empty);
    let (invisible_vertices, invisible_indices) = tessellate(&invisible);

    assert!(empty_vertices.is_empty());
    assert!(empty_indices.is_empty());
    assert!(invisible_vertices.is_empty());
    assert!(invisible_indices.is_empty());
}
