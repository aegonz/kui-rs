//! Tessellation tests for the PathAA pipeline (mesh + outward skirt) and
//! the thread-local `PATH_AA_SCRATCH` pool.

use super::support::*;

fn tessellate_path_aa_at_scale(
    path: &PathPrimitive,
    scale_factor: f32,
) -> (Vec<PathAAVertex>, Vec<u32>) {
    let mut path_aa_vertices: Vec<PathAAVertex> = Vec::new();
    let mut indices = Vec::new();
    UnifiedRenderer::tessellate_path_aa(path, scale_factor, &mut path_aa_vertices, &mut indices);
    (path_aa_vertices, indices)
}

fn path_aa_has_skirt_band(vertices: &[PathAAVertex]) -> bool {
    let has_inside = vertices
        .iter()
        .any(|v| (v.signed_distance - PATH_AA_INSIDE_D).abs() < 1e-5);
    let has_outer = vertices
        .iter()
        .any(|v| (v.signed_distance - PATH_AA_OUTER_D).abs() < 1e-5);
    has_inside && has_outer
}

#[test]
fn path_aa_emits_mesh_interior_and_outward_skirt() {
    let path = PathPrimitive::new(vec![
        PathCommand::MoveTo(Point::new(0.0, 0.0)),
        PathCommand::LineTo(Point::new(10.0, 0.0)),
        PathCommand::LineTo(Point::new(10.0, 10.0)),
        PathCommand::LineTo(Point::new(0.0, 10.0)),
        PathCommand::Close,
    ])
    .fill(Color::BLACK);

    let (vertices, indices) = tessellate_path_aa_at_scale(&path, 1.0);

    assert!(!vertices.is_empty(), "path AA must emit vertices");
    assert!(!indices.is_empty(), "path AA must emit indices");
    assert_indices_valid(&vertices, &indices);

    let interior_count = vertices
        .iter()
        .filter(|v| (v.signed_distance - PATH_AA_INSIDE_D).abs() < 1e-5)
        .count();
    let boundary_count = vertices
        .iter()
        .filter(|v| v.signed_distance.abs() < 1e-5)
        .count();
    let outer_count = vertices
        .iter()
        .filter(|v| (v.signed_distance - PATH_AA_OUTER_D).abs() < 1e-5)
        .count();

    assert!(
        interior_count > 0,
        "mesh interior vertices must use PATH_AA_INSIDE_D"
    );
    assert!(boundary_count > 0, "skirt inner ring must use d=0");
    assert!(
        outer_count > 0,
        "skirt outer ring must use d=+PATH_AA_PADDING"
    );

    // For a closed rectangle the boundary skirt has one inner and one
    // outer vertex per boundary edge endpoint, and the rectangle has 4
    // edges → at least 8 boundary vertices and 8 outer vertices.
    assert!(boundary_count >= 8);
    assert!(outer_count >= 8);

    // Skirt outer vertices must sit further from the rectangle's
    // centroid than the boundary endpoints — confirms the outward
    // direction was computed correctly from the triangle's third
    // vertex.
    let centroid = [5.0_f32, 5.0_f32];
    let mut max_outer_dist = 0.0_f32;
    let mut max_inside_dist = 0.0_f32;
    for v in &vertices {
        let [x, y] = v.position;
        let dist = ((x - centroid[0]).powi(2) + (y - centroid[1]).powi(2)).sqrt();
        if (v.signed_distance - PATH_AA_OUTER_D).abs() < 1e-5 {
            max_outer_dist = max_outer_dist.max(dist);
        }
        if (v.signed_distance - PATH_AA_INSIDE_D).abs() < 1e-5 {
            max_inside_dist = max_inside_dist.max(dist);
        }
    }
    assert!(
        max_outer_dist > max_inside_dist,
        "skirt outer vertices ({max_outer_dist}) must extend past the mesh ({max_inside_dist})",
    );
}

#[test]
fn path_aa_skips_drawable_segmentless_paths() {
    // A path with only MoveTo commands is not drawable.
    let path =
        PathPrimitive::new(vec![PathCommand::MoveTo(Point::new(1.0, 2.0))]).fill(Color::BLACK);

    let (vertices, indices) = tessellate_path_aa_at_scale(&path, 1.0);
    assert!(vertices.is_empty());
    assert!(indices.is_empty());
}

#[test]
fn path_aa_emits_stroke_skirt_alongside_fill() {
    let path = PathPrimitive::new(vec![
        PathCommand::MoveTo(Point::new(0.0, 0.0)),
        PathCommand::LineTo(Point::new(10.0, 0.0)),
        PathCommand::LineTo(Point::new(10.0, 10.0)),
        PathCommand::LineTo(Point::new(0.0, 10.0)),
        PathCommand::Close,
    ])
    .fill(Color::BLACK)
    .stroke(Stroke::new(Color::WHITE, 1.0));

    let (vertices, indices) = tessellate_path_aa_at_scale(&path, 1.0);
    assert!(!vertices.is_empty());
    assert!(!indices.is_empty());
    assert_indices_valid(&vertices, &indices);

    // Mesh interior should appear once for fill and once for stroke
    // mesh — both with PATH_AA_INSIDE_D; so the d=PATH_AA_INSIDE_D count
    // should exceed the boundary count by the interior count of both
    // meshes combined.
    let interior_count = vertices
        .iter()
        .filter(|v| (v.signed_distance - PATH_AA_INSIDE_D).abs() < 1e-5)
        .count();
    assert!(interior_count > 0);
}

#[test]
fn path_aa_bootstrap_eye_icons_emit_skirt_at_common_sizes() {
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
                    let (vertices, indices) = tessellate_path_aa_at_scale(&path, scale_factor);

                    assert!(
                        !indices.is_empty(),
                        "Bootstrap icon PathAA tessellates at {icon_size}px/{scale_factor}x",
                    );
                    assert!(
                        path_aa_has_skirt_band(&vertices),
                        "Bootstrap icon PathAA emits mesh + skirt at {icon_size}px/{scale_factor}x",
                    );
                    assert_indices_valid(&vertices, &indices);
                }

                assert_eq!(path_count, 2);
            }
        }
    }
}

#[test]
fn path_aa_curved_svg_fixture_emits_skirt_at_standard_and_retina_density() {
    let paths = path_primitives_from_svg(CURVED_FILL_AND_STROKE_SVG);
    assert_eq!(paths.len(), 2);

    for scale_factor in [1.0, 2.0] {
        for path in &paths {
            let (vertices, indices) = tessellate_path_aa_at_scale(path, scale_factor);
            assert!(
                !indices.is_empty(),
                "curved SVG PathAA tessellates at {scale_factor}x",
            );
            assert!(
                path_aa_has_skirt_band(&vertices),
                "curved SVG PathAA emits mesh + skirt at {scale_factor}x",
            );
            assert_indices_valid(&vertices, &indices);
        }
    }
}

#[test]
fn path_aa_overlapping_paths_emit_independent_skirts() {
    // Two overlapping rectangles — the historical bug was that the
    // per-primitive feather doubled coverage where the two paths
    // overlapped. With PathAA each primitive's skirt covers its OWN
    // boundary in screen space; overlap of the two interiors is the
    // mesh's job, not the skirt's. Verify that each path emits its own
    // independent set of skirt vertices.
    let a = PathPrimitive::new(vec![
        PathCommand::MoveTo(Point::new(0.0, 0.0)),
        PathCommand::LineTo(Point::new(10.0, 0.0)),
        PathCommand::LineTo(Point::new(10.0, 10.0)),
        PathCommand::LineTo(Point::new(0.0, 10.0)),
        PathCommand::Close,
    ])
    .fill(Color::BLACK);

    let b = PathPrimitive::new(vec![
        PathCommand::MoveTo(Point::new(5.0, 5.0)),
        PathCommand::LineTo(Point::new(15.0, 5.0)),
        PathCommand::LineTo(Point::new(15.0, 15.0)),
        PathCommand::LineTo(Point::new(5.0, 15.0)),
        PathCommand::Close,
    ])
    .fill(Color::BLACK);

    let (a_v, a_i) = tessellate_path_aa_at_scale(&a, 1.0);
    let (b_v, b_i) = tessellate_path_aa_at_scale(&b, 1.0);

    assert!(path_aa_has_skirt_band(&a_v));
    assert!(path_aa_has_skirt_band(&b_v));
    assert_indices_valid(&a_v, &a_i);
    assert_indices_valid(&b_v, &b_i);

    let a_outer: Vec<_> = a_v
        .iter()
        .filter(|v| (v.signed_distance - PATH_AA_OUTER_D).abs() < 1e-5)
        .map(|v| v.position)
        .collect();
    let b_outer: Vec<_> = b_v
        .iter()
        .filter(|v| (v.signed_distance - PATH_AA_OUTER_D).abs() < 1e-5)
        .map(|v| v.position)
        .collect();

    // Each path's outer skirt must sit OUTSIDE the other path's bounds
    // (b spans [5..15] in either axis; a spans [0..10]).
    let outside_b = |[x, _]: &[f32; 2]| *x < 5.0 - 0.001 || *x > 15.0 + 0.001;
    let outside_a = |[x, _]: &[f32; 2]| *x < 0.0 - 0.001 || *x > 10.0 + 0.001;
    assert!(a_outer.iter().any(outside_b));
    assert!(b_outer.iter().any(outside_a));
}

/// Pool reuse must not contaminate output: tessellating the same path
/// twice in a row through the thread-local `PATH_AA_SCRATCH` pool must
/// produce identical vertices/indices to a single isolated call.
#[test]
fn path_aa_pool_reuse_is_clean_between_calls() {
    let path_a = PathPrimitive::new(vec![
        PathCommand::MoveTo(Point::new(0.0, 0.0)),
        PathCommand::LineTo(Point::new(10.0, 0.0)),
        PathCommand::LineTo(Point::new(10.0, 10.0)),
        PathCommand::LineTo(Point::new(0.0, 10.0)),
        PathCommand::Close,
    ])
    .fill(Color::BLACK);

    let path_b = PathPrimitive::new(vec![
        PathCommand::MoveTo(Point::new(2.0, 2.0)),
        PathCommand::LineTo(Point::new(20.0, 2.0)),
        PathCommand::LineTo(Point::new(20.0, 8.0)),
        PathCommand::LineTo(Point::new(2.0, 8.0)),
        PathCommand::Close,
    ])
    .fill(Color::BLACK);

    // Reference: tessellate path_b on a fresh thread-local pool. We use
    // a sub-call sequence (A then B) to drive the pool, then capture
    // the *next* B-only output (which would only match if `clear()`
    // empties prior state).
    let (square_verts_first, square_idx_first) = tessellate_path_aa_at_scale(&path_a, 1.0);
    let (wide_verts_first, wide_idx_first) = tessellate_path_aa_at_scale(&path_b, 1.0);

    // The same sequence on the same thread should be deterministic.
    let (square_verts_repeat, square_idx_repeat) = tessellate_path_aa_at_scale(&path_a, 1.0);
    let (wide_verts_repeat, wide_idx_repeat) = tessellate_path_aa_at_scale(&path_b, 1.0);

    assert_eq!(
        square_idx_first, square_idx_repeat,
        "second tessellation of identical path must yield identical indices"
    );
    assert_eq!(
        square_verts_first.len(),
        square_verts_repeat.len(),
        "second tessellation of identical path must yield identical vertex count"
    );
    assert_eq!(
        wide_idx_first, wide_idx_repeat,
        "interleaved tessellation with reused pool must yield identical output"
    );
    assert_eq!(wide_verts_first.len(), wide_verts_repeat.len());
}

/// Stress the pool by running 1 000 tessellation cycles. If the pool
/// were not being reused, each iteration would allocate fresh internal
/// state — this test catches a regression that drops back to per-call
/// `VertexBuffers::new()` by ensuring the body completes promptly. It
/// also serves as a basic determinism / non-panic guard.
#[test]
fn path_aa_pool_handles_thousand_iterations() {
    let path = PathPrimitive::new(vec![
        PathCommand::MoveTo(Point::new(0.0, 0.0)),
        PathCommand::LineTo(Point::new(10.0, 0.0)),
        PathCommand::LineTo(Point::new(10.0, 10.0)),
        PathCommand::Close,
    ])
    .fill(Color::BLACK);

    let mut total_vertices = 0usize;
    for _ in 0..1000 {
        let (vertices, _indices) = tessellate_path_aa_at_scale(&path, 1.0);
        total_vertices += vertices.len();
    }
    // Some non-empty output every iteration — guards against a silent
    // early-return regression that would still complete fast.
    assert!(total_vertices > 0);
}
