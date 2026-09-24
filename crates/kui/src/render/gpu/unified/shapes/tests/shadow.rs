//! Tessellation tests for inset shadows.

use super::support::*;

fn tessellate_inset(shadow: &crate::render::ShadowPrimitive) -> (Vec<RoundedRectVertex>, Vec<u32>) {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    UnifiedRenderer::tessellate_inset_shadow_into(shadow, 1.0, &mut vertices, &mut indices);
    (vertices, indices)
}

fn assert_inset_sdf_geometry(
    vertices: &[RoundedRectVertex],
    indices: &[u32],
    outer_rect: [f32; 4],
    outer_radii: [f32; 4],
    inner_rect: [f32; 4],
    inner_radii: [f32; 4],
) {
    assert_eq!(vertices.len(), 4);
    assert_eq!(indices.len(), 6);
    assert_indices_valid(vertices, indices);
    assert!(vertices.iter().all(|vertex| {
        vertex.rect == outer_rect
            && vertex.radii == outer_radii
            && vertex.params == [RoundedRectVertex::SDF_ROUNDED_INSET, 0.0]
            && vertex.secondary_rect == inner_rect
            && vertex.secondary_radii == inner_radii
    }));
    assert!(
        vertices
            .iter()
            .any(|vertex| approx_eq(vertex.position[0], outer_rect[0] - SDF_ROUNDED_RECT_PADDING))
    );
    assert!(
        vertices
            .iter()
            .any(|vertex| approx_eq(vertex.position[0], outer_rect[2] + SDF_ROUNDED_RECT_PADDING))
    );
    assert!(
        vertices
            .iter()
            .any(|vertex| approx_eq(vertex.position[1], outer_rect[1] - SDF_ROUNDED_RECT_PADDING))
    );
    assert!(
        vertices
            .iter()
            .any(|vertex| approx_eq(vertex.position[1], outer_rect[3] + SDF_ROUNDED_RECT_PADDING))
    );
}

#[test]
fn inset_shadow_with_zero_radii_emits_sdf_ring() {
    use crate::render::ShadowPrimitive;
    use crate::style::Shadow;
    let shadow = ShadowPrimitive::new(
        crate::layout::Rect::from_xywh(0.0, 0.0, 100.0, 50.0),
        crate::layout::CornerRadii::ZERO,
        Shadow::inset(0.0, 1.0, 0.0, Color::rgba(255, 255, 255, 64)).with_spread(1.0),
    );
    let (vertices, indices) = tessellate_inset(&shadow);
    assert_inset_sdf_geometry(
        &vertices,
        &indices,
        [0.0, 0.0, 100.0, 50.0],
        [0.0; 4],
        [1.0, 2.0, 99.0, 49.0],
        [0.0; 4],
    );
}

#[test]
fn inset_shadow_records_outer_corner_radii_for_sdf() {
    use crate::render::ShadowPrimitive;
    use crate::style::Shadow;
    let shadow = ShadowPrimitive::new(
        crate::layout::Rect::from_xywh(0.0, 0.0, 200.0, 100.0),
        crate::layout::CornerRadii::all(14.0),
        Shadow::inset(0.0, 0.0, 0.0, Color::rgba(255, 255, 255, 64)),
    );
    let (vertices, indices) = tessellate_inset(&shadow);
    assert_inset_sdf_geometry(
        &vertices,
        &indices,
        [0.0, 0.0, 200.0, 100.0],
        [14.0; 4],
        [1.0, 1.0, 199.0, 99.0],
        [13.0; 4],
    );
}

#[test]
fn inset_shadow_inner_radius_shrinks_per_css_box_border_radius_semantics() {
    // Outer 14, top thickness 2, others 1 → inner top-left radius =
    // max(0, 14 - max(2, 1)) = 12. Top-right same. Bottom corners get
    // max(1, 1) = 1 → inner radius = 13.
    use crate::render::ShadowPrimitive;
    use crate::style::Shadow;
    let shadow = ShadowPrimitive::new(
        crate::layout::Rect::from_xywh(0.0, 0.0, 200.0, 100.0),
        crate::layout::CornerRadii::all(14.0),
        Shadow::inset(0.0, 1.0, 0.0, Color::rgba(255, 255, 255, 64)),
    );
    let (vertices, indices) = tessellate_inset(&shadow);
    assert_inset_sdf_geometry(
        &vertices,
        &indices,
        [0.0, 0.0, 200.0, 100.0],
        [14.0; 4],
        [1.0, 2.0, 199.0, 99.0],
        [12.0, 12.0, 13.0, 13.0],
    );
}

#[test]
fn inset_shadow_with_offset_emphasis_produces_thicker_top_band() {
    // `inset 0 1 0 white` on sharp corners → top thickness 2, others 1.
    // Top inner edge sits at y = 2; bottom inner edge sits at y = 49.
    use crate::render::ShadowPrimitive;
    use crate::style::Shadow;
    let shadow = ShadowPrimitive::new(
        crate::layout::Rect::from_xywh(0.0, 0.0, 100.0, 50.0),
        crate::layout::CornerRadii::ZERO,
        Shadow::inset(0.0, 1.0, 0.0, Color::rgba(255, 255, 255, 64)),
    );
    let (vertices, _) = tessellate_inset(&shadow);
    assert_eq!(vertices[0].secondary_rect, [1.0, 2.0, 99.0, 49.0]);
}

#[test]
fn inset_shadow_skips_rendering_when_attenuated_alpha_zero() {
    // Heavy blur on a low-alpha source should produce attenuated alpha
    // that rounds to 0 → no geometry emitted.
    use crate::render::ShadowPrimitive;
    use crate::style::Shadow;
    let shadow = ShadowPrimitive::new(
        crate::layout::Rect::from_xywh(0.0, 0.0, 100.0, 50.0),
        crate::layout::CornerRadii::ZERO,
        Shadow::inset(0.0, 0.0, 200.0, Color::rgba(255, 255, 255, 1)),
    );
    let (vertices, indices) = tessellate_inset(&shadow);
    assert!(vertices.is_empty());
    assert!(indices.is_empty());
}

#[test]
fn inset_shadow_skips_when_zero_extent_zero_offset() {
    // Degenerate: zero blur, zero spread, zero offset → extent clamps
    // to 1 (we still want at least a 1px hairline). Confirm geometry
    // is emitted (i.e. we don't accidentally early-return in the
    // sane-defaults case).
    use crate::render::ShadowPrimitive;
    use crate::style::Shadow;
    let shadow = ShadowPrimitive::new(
        crate::layout::Rect::from_xywh(0.0, 0.0, 100.0, 50.0),
        crate::layout::CornerRadii::ZERO,
        Shadow::inset(0.0, 0.0, 0.0, Color::rgba(255, 255, 255, 64)),
    );
    let (vertices, indices) = tessellate_inset(&shadow);
    assert_inset_sdf_geometry(
        &vertices,
        &indices,
        [0.0, 0.0, 100.0, 50.0],
        [0.0; 4],
        [1.0, 1.0, 99.0, 49.0],
        [0.0; 4],
    );
}

#[test]
fn inset_shadow_skips_when_bounds_invalid() {
    use crate::render::ShadowPrimitive;
    use crate::style::Shadow;
    let shadow = ShadowPrimitive::new(
        crate::layout::Rect::from_xywh(0.0, 0.0, 0.0, 50.0),
        crate::layout::CornerRadii::ZERO,
        Shadow::inset(0.0, 1.0, 0.0, Color::rgba(255, 255, 255, 64)),
    );
    let (vertices, indices) = tessellate_inset(&shadow);
    assert!(vertices.is_empty());
    assert!(indices.is_empty());
}
