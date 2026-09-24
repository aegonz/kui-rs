//! Helpers and fixtures shared across the `shapes` test submodules.
//!
//! Re-exports everything in the parent `shapes` module scope (which itself
//! re-exports the `base` items and lyon/style types under `#[cfg(test)]`)
//! so each cluster file's only `use` line is `use super::support::*;`.

#![allow(dead_code)] // submodules may not use every helper

pub(super) use super::super::*;

pub(super) use crate::icon::{IconDocument, IconPalette};
pub(super) use crate::layout::{Point, Transform2D};
pub(super) use crate::render::{FillRule, PathCommand, PathPrimitive, Primitive};
pub(super) use crate::style::{
    Color, GradientStop, LineCap, LineJoin, RadialSize, Stroke, UnitPoint,
};
pub(super) use crate::svg::SvgDocument;

pub(super) const BOOTSTRAP_EYE_FILL_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" class="bi bi-eye-fill" viewBox="0 0 16 16">
  <path d="M10.5 8a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0"/>
  <path d="M0 8s3-5.5 8-5.5S16 8 16 8s-3 5.5-8 5.5S0 8 0 8m8 3.5a3.5 3.5 0 1 0 0-7 3.5 3.5 0 0 0 0 7"/>
</svg>"#;

pub(super) const BOOTSTRAP_EYE_SLASH_FILL_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" class="bi bi-eye-slash-fill" viewBox="0 0 16 16">
  <path d="m10.79 12.912-1.614-1.615a3.5 3.5 0 0 1-4.474-4.474l-2.06-2.06C.938 6.278 0 8 0 8s3 5.5 8 5.5a7 7 0 0 0 2.79-.588M5.21 3.088A7 7 0 0 1 8 2.5c5 0 8 5.5 8 5.5s-.939 1.721-2.641 3.238l-2.062-2.062a3.5 3.5 0 0 0-4.474-4.474z"/>
  <path d="M5.525 7.646a2.5 2.5 0 0 0 2.829 2.829zm4.95.708-2.829-2.83a2.5 2.5 0 0 1 2.829 2.829zm3.171 6-12-12 .708-.708 12 12z"/>
</svg>"#;

pub(super) const CURVED_FILL_AND_STROKE_SVG: &str = r##"<svg width="24" height="24" viewBox="0 0 24 24">
  <path d="M3 19 C5 5 19 5 21 19 C16 15 8 15 3 19 Z" fill="#111"/>
  <path d="M4 12 C8 4 16 4 20 12" fill="none" stroke="#111" stroke-width="1.5" stroke-linecap="round"/>
</svg>"##;

pub(super) fn tessellate(path: &PathPrimitive) -> (Vec<UnifiedVertex>, Vec<u32>) {
    tessellate_at_scale(path, 1.0)
}

pub(super) fn tessellate_at_scale(
    path: &PathPrimitive,
    scale_factor: f32,
) -> (Vec<UnifiedVertex>, Vec<u32>) {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    UnifiedRenderer::tessellate_path_into(
        path,
        [0.0, 0.0],
        scale_factor,
        UnifiedVertex::NO_CLIP,
        &mut vertices,
        &mut indices,
    );
    (vertices, indices)
}

pub(super) fn transparent_vertex_count(vertices: &[UnifiedVertex]) -> usize {
    vertices
        .iter()
        .filter(|vertex| vertex.color[3] <= f32::EPSILON)
        .count()
}

pub(super) fn has_edge_coverage_band(vertices: &[UnifiedVertex]) -> bool {
    transparent_vertex_count(vertices) > 0 && vertices.iter().any(|vertex| vertex.color[3] > 0.0)
}

pub(super) fn path_primitives_from_svg(svg: &str) -> Vec<PathPrimitive> {
    let document = SvgDocument::from_str(svg).unwrap();
    let mut paths = Vec::new();
    for primitive in document.primitives() {
        collect_path_primitives(primitive, &mut paths);
    }
    paths
}

pub(super) fn collect_path_primitives(primitive: &Primitive, paths: &mut Vec<PathPrimitive>) {
    match primitive {
        Primitive::Path(path) => paths.push(path.clone()),
        Primitive::Group(group) => {
            for child in &group.primitives {
                collect_path_primitives(child, paths);
            }
        }
        Primitive::Rect(_)
        | Primitive::Circle(_)
        | Primitive::Line(_)
        | Primitive::Text(_)
        | Primitive::Image(_)
        | Primitive::StaticGraphic(_)
        | Primitive::Shadow(_)
        | Primitive::BackdropBlur(_)
        | Primitive::Shader(_) => {}
    }
}

pub(super) fn fill_vertex_count_at_tolerance(
    path: &PathPrimitive,
    scale_factor: f32,
    tolerance: f32,
) -> usize {
    let lyon_path = UnifiedRenderer::build_lyon_path(path, scale_factor);
    let mut geometry = VertexBuffers::<UnifiedVertex, u32>::new();
    let mut tessellator = FillTessellator::new();
    let options = FillOptions::default()
        .with_fill_rule(UnifiedRenderer::lyon_fill_rule(path.fill_rule))
        .with_tolerance(tolerance);
    tessellator
        .tessellate_path(
            &lyon_path,
            &options,
            &mut BuffersBuilder::new(&mut geometry, |vertex: lyon_tessellation::FillVertex| {
                let position = vertex.position();
                UnifiedVertex::solid(
                    [position.x, position.y],
                    [1.0; 4],
                    [0.0, 0.0],
                    UnifiedVertex::NO_CLIP,
                )
            }),
        )
        .unwrap();
    geometry.vertices.len()
}

pub(super) fn assert_indices_valid<T>(vertices: &[T], indices: &[u32]) {
    let vertex_count = vertices.len() as u32;
    assert!(
        indices.iter().all(|index| *index < vertex_count),
        "all indices must reference emitted vertices",
    );
}

pub(super) fn approx_eq(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.001
}
