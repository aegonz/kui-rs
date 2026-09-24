//! Tessellation tests for rounded rectangles (fill, gradient, stroke).

use super::support::*;

#[test]
fn rounded_rect_fill_emits_sdf_quad_with_edge_padding() {
    let mut vertices = Vec::<RoundedRectVertex>::new();
    let mut indices = Vec::new();
    UnifiedRenderer::tessellate_rounded_rect_fill_with_color(
        10.0,
        20.0,
        110.0,
        70.0,
        [12.0; 4],
        &mut vertices,
        &mut indices,
        |point| [point[0] / 200.0, point[1] / 200.0, 0.25, 1.0],
    );

    assert!(!vertices.is_empty());
    assert!(!indices.is_empty());
    assert_indices_valid(&vertices, &indices);
    assert_eq!(vertices.len(), 4);
    assert_eq!(indices.len(), 6);
    assert!(vertices.iter().all(|vertex| {
        vertex.rect == [10.0, 20.0, 110.0, 70.0]
            && vertex.radii == [12.0; 4]
            && vertex.params[0] == RoundedRectVertex::SDF_ROUNDED_FILL
            && vertex.params[1] == 0.0
            && vertex.color[3] == 1.0
    }));
    assert!(
        vertices
            .iter()
            .any(|vertex| approx_eq(vertex.position[0], 10.0 - SDF_ROUNDED_RECT_PADDING))
    );
    assert!(
        vertices
            .iter()
            .any(|vertex| approx_eq(vertex.position[0], 110.0 + SDF_ROUNDED_RECT_PADDING))
    );
    assert!(
        vertices
            .iter()
            .any(|vertex| approx_eq(vertex.position[1], 20.0 - SDF_ROUNDED_RECT_PADDING))
    );
    assert!(
        vertices
            .iter()
            .any(|vertex| approx_eq(vertex.position[1], 70.0 + SDF_ROUNDED_RECT_PADDING))
    );

    for vertex in &vertices {
        assert!(approx_eq(vertex.color[0], vertex.position[0] / 200.0));
        assert!(approx_eq(vertex.color[1], vertex.position[1] / 200.0));
        assert!(approx_eq(vertex.color[2], 0.25));
    }
}

#[test]
fn rounded_rect_gradient_fill_uses_sdf_grid() {
    let mut vertices = Vec::new();
    let mut rounded_vertices = Vec::<RoundedRectVertex>::new();
    let mut indices = Vec::new();
    let paint = Paint::radial(
        UnitPoint::CENTER,
        RadialSize::Percent {
            rx_pct: 0.5,
            ry_pct: 0.5,
        },
        [
            GradientStop::new(0.0, Color::WHITE),
            GradientStop::new(1.0, Color::BLACK),
        ],
    );

    UnifiedRenderer::tessellate_rounded_rect_paint(
        10.0,
        20.0,
        110.0,
        70.0,
        [12.0; 4],
        &paint,
        1.0,
        [0.0, 0.0],
        UnifiedVertex::NO_CLIP,
        &mut vertices,
        &mut rounded_vertices,
        &mut indices,
    );

    assert!(vertices.is_empty());
    assert_eq!(rounded_vertices.len(), 65 * 65);
    assert!(!indices.is_empty());
    assert_indices_valid(&rounded_vertices, &indices);
    assert!(rounded_vertices.iter().all(|vertex| {
        vertex.rect == [10.0, 20.0, 110.0, 70.0]
            && vertex.params[0] == RoundedRectVertex::SDF_ROUNDED_FILL
    }));
}

#[test]
fn rounded_rect_linear_gradient_fill_uses_sdf_quad() {
    let mut vertices = Vec::new();
    let mut rounded_vertices = Vec::<RoundedRectVertex>::new();
    let mut indices = Vec::new();
    let paint = Paint::linear(
        90.0,
        [
            GradientStop::new(0.0, Color::BLACK),
            GradientStop::new(1.0, Color::WHITE),
        ],
    );

    UnifiedRenderer::tessellate_rounded_rect_paint(
        10.0,
        20.0,
        110.0,
        70.0,
        [12.0; 4],
        &paint,
        1.0,
        [0.0, 0.0],
        UnifiedVertex::NO_CLIP,
        &mut vertices,
        &mut rounded_vertices,
        &mut indices,
    );

    assert!(vertices.is_empty());
    assert_eq!(rounded_vertices.len(), 4);
    assert_eq!(indices.len(), 6);
    assert_indices_valid(&rounded_vertices, &indices);
}

#[test]
fn sharp_linear_gradient_uses_four_vertex_quad() {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let paint = Paint::linear(
        90.0,
        [
            GradientStop::new(0.0, Color::BLACK),
            GradientStop::new(1.0, Color::WHITE),
        ],
    );

    UnifiedRenderer::tessellate_rect_gradient(
        0.0,
        0.0,
        100.0,
        50.0,
        &paint,
        1.0,
        [0.0, 0.0],
        UnifiedVertex::NO_CLIP,
        &mut vertices,
        &mut indices,
    );

    assert_eq!(vertices.len(), 4);
    assert_eq!(indices.len(), 6);
    assert_indices_valid(&vertices, &indices);
    assert!(vertices[1].color[0] > vertices[0].color[0]);
}

#[test]
fn rounded_rect_stroke_uses_shader_sdf_coverage() {
    let mut vertices = Vec::<RoundedRectVertex>::new();
    let mut indices = Vec::new();
    let color = [0.9, 0.1, 0.2, 1.0];
    UnifiedRenderer::tessellate_rounded_rect_stroke(
        10.0,
        20.0,
        110.0,
        70.0,
        [12.0; 4],
        2.0,
        color,
        &mut vertices,
        &mut indices,
    );

    assert!(!vertices.is_empty());
    assert!(!indices.is_empty());
    assert_indices_valid(&vertices, &indices);
    assert_eq!(vertices.len(), 4);
    assert_eq!(indices.len(), 6);
    assert!(vertices.iter().all(|vertex| {
        vertex.rect == [10.0, 20.0, 110.0, 70.0]
            && vertex.radii == [12.0; 4]
            && vertex.params[0] == RoundedRectVertex::SDF_ROUNDED_STROKE
            && vertex.params[1] == 2.0
            && vertex.color == color
    }));
    assert!(vertices.iter().any(|vertex| vertex.position[0] < 10.0));
    assert!(vertices.iter().any(|vertex| vertex.position[0] > 110.0));
    assert!(vertices.iter().any(|vertex| vertex.position[1] < 20.0));
    assert!(vertices.iter().any(|vertex| vertex.position[1] > 70.0));
}

#[test]
fn rounded_rect_thin_stroke_keeps_valid_sdf_geometry() {
    let mut vertices = Vec::<RoundedRectVertex>::new();
    let mut indices = Vec::new();
    UnifiedRenderer::tessellate_rounded_rect_stroke(
        10.0,
        20.0,
        110.0,
        70.0,
        [12.0; 4],
        0.5,
        [0.2, 0.4, 0.6, 1.0],
        &mut vertices,
        &mut indices,
    );

    assert!(!vertices.is_empty());
    assert!(!indices.is_empty());
    assert_indices_valid(&vertices, &indices);
    assert_eq!(vertices.len(), 4);
    assert!(
        vertices
            .iter()
            .all(|vertex| vertex.position[0].is_finite() && vertex.position[1].is_finite())
    );
    assert!(
        vertices
            .iter()
            .all(|vertex| vertex.params == [RoundedRectVertex::SDF_ROUNDED_STROKE, 0.5])
    );
}
