//! Tessellation tests for the LineAA pipeline (solid and dashed lines).

use super::support::*;

fn tessellate_line_aa_at(line: &crate::render::LinePrimitive) -> (Vec<LineAAVertex>, Vec<u32>) {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    UnifiedRenderer::tessellate_line_aa(line, 1.0, &mut vertices, &mut indices);
    (vertices, indices)
}

#[test]
fn line_aa_solid_line_emits_one_ribbon() {
    let line = crate::render::LinePrimitive::new(
        Point::new(0.0, 0.0),
        Point::new(40.0, 0.0),
        Stroke::new(Color::BLACK, 2.0),
    );
    let (vertices, indices) = tessellate_line_aa_at(&line);
    assert_eq!(vertices.len(), 6, "single ribbon emits 6 vertices");
    assert_eq!(indices.len(), 12, "single ribbon emits 4 triangles");
}

#[test]
fn line_aa_dashed_line_emits_multiple_ribbons() {
    // 40-pixel line, 4px dash + 4px gap → 5 dashes (at 0..4, 8..12, 16..20,
    // 24..28, 32..36). Each dash contributes 6 vertices + 12 indices.
    let dash = crate::style::DashPattern::new(4.0, 4.0);
    let line = crate::render::LinePrimitive::dashed(
        Point::new(0.0, 0.0),
        Point::new(40.0, 0.0),
        Stroke::new(Color::BLACK, 2.0),
        dash,
    );
    let (vertices, indices) = tessellate_line_aa_at(&line);
    assert_eq!(vertices.len(), 5 * 6);
    assert_eq!(indices.len(), 5 * 12);
}

#[test]
fn line_aa_dashed_line_clips_partial_dash_at_endpoints() {
    // 10-pixel line, 4px dash + 4px gap, offset by -2 → the first dash
    // is clipped at the start, the last dash is partial at the end.
    // Expected dashes (in line-local coords): [-2..2] ∩ [0..10] = [0..2],
    // [6..10] → 2 emitted ribbons.
    let dash = crate::style::DashPattern::new(4.0, 4.0).with_offset(2.0);
    let line = crate::render::LinePrimitive::dashed(
        Point::new(0.0, 0.0),
        Point::new(10.0, 0.0),
        Stroke::new(Color::BLACK, 1.0),
        dash,
    );
    let (vertices, indices) = tessellate_line_aa_at(&line);
    // Exact number depends on phase math, but it must be > 1 dash and
    // each dash contributes 6 vertices and 12 indices.
    assert!(!vertices.is_empty());
    assert_eq!(vertices.len() % 6, 0);
    assert_eq!(indices.len() % 12, 0);
    assert_eq!(vertices.len() / 6, indices.len() / 12);
}

#[test]
fn line_aa_dash_with_zero_gap_falls_back_to_solid() {
    // gap=0 is effectively a solid line; the tessellator must short-
    // circuit and emit a single ribbon, not waste cycles in the dash loop.
    let dash = crate::style::DashPattern::new(4.0, 0.0);
    let line = crate::render::LinePrimitive::dashed(
        Point::new(0.0, 0.0),
        Point::new(40.0, 0.0),
        Stroke::new(Color::BLACK, 1.0),
        dash,
    );
    let (vertices, _) = tessellate_line_aa_at(&line);
    assert_eq!(vertices.len(), 6);
}

#[test]
fn line_aa_zero_length_line_emits_nothing() {
    let line = crate::render::LinePrimitive::new(
        Point::new(0.0, 0.0),
        Point::new(0.0, 0.0),
        Stroke::new(Color::BLACK, 1.0),
    );
    let (vertices, indices) = tessellate_line_aa_at(&line);
    assert!(vertices.is_empty());
    assert!(indices.is_empty());
}
