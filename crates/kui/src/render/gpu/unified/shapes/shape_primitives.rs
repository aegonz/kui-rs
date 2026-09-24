//! Shape-primitive tessellation: rects, rounded rects, circles, and lines.
//!
//! These methods convert non-path shape primitives into triangle
//! vertices/indices that share the white-pixel UV from the unified atlas.
//! Rounded rectangles route through shader-side SDF coverage; circles use
//! a feathered triangle fan; the line-AA pipeline emits LUT-sampled
//! ribbons. Path / shadow tessellation lives in the sibling
//! `paths_shadows` module.

use crate::render::{CirclePrimitive, LinePrimitive, RectPrimitive};
use crate::style::Paint;

use super::super::super::line_aa::LINE_AA_LUT_RANGE;
use super::super::super::tessellation::{FEATHERING, color_to_linear, segments_for_radius};
use super::super::super::types::{LineAAVertex, RoundedRectVertex, UnifiedVertex};
use super::super::UnifiedRenderer;
#[cfg(test)]
use super::super::support::RoundedRectKey;

use super::base::{SDF_ROUNDED_RECT_PADDING, sample_paint_at_box};

impl UnifiedRenderer {
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn tessellate_rect(
        &mut self,
        rect: &RectPrimitive,
        white_uv: [f32; 2],
        scale_factor: f32,
        clip_rect: [f32; 4],
        vertices: &mut Vec<UnifiedVertex>,
        rounded_vertices: &mut Vec<RoundedRectVertex>,
        indices: &mut Vec<u32>,
    ) {
        let has_fill = rect.fill.as_ref().is_some_and(|p| !p.is_transparent());
        let has_stroke = rect.stroke.is_some_and(|s| !s.is_none());

        if !has_fill && !has_stroke {
            return;
        }

        // Resolve to world-space first via the per-primitive transform.
        // We take the AABB of the transformed quad here for shape parity
        // with the historical emit-time `transform_rect` path; a future
        // step (rotated rect rendering) will emit individually-transformed
        // corners.
        let world_bounds = rect.world_bounds();
        let x0 = world_bounds.left() * scale_factor;
        let y0 = world_bounds.top() * scale_factor;
        let x1 = world_bounds.right() * scale_factor;
        let y1 = world_bounds.bottom() * scale_factor;

        if let Some(paint) = &rect.fill
            && !paint.is_transparent()
        {
            let has_radius = rect.corner_radii.top_left > 0.0
                || rect.corner_radii.top_right > 0.0
                || rect.corner_radii.bottom_left > 0.0
                || rect.corner_radii.bottom_right > 0.0;

            // Solid + non-rounded → fast 2-triangle path. Gradients and
            // rounded rects route through sampled geometry so each emitted
            // vertex samples the paint at its own position. For radial
            // gradients especially this is required: a 4-corner sample can
            // miss the bright centre entirely.
            if !has_radius && paint.is_solid() {
                let base = vertices.len() as u32;
                let color = sample_paint_at_box(paint, x0, y0, x0, y0, x1, y1, scale_factor);
                vertices.extend([
                    UnifiedVertex::solid([x0, y0], color, white_uv, clip_rect),
                    UnifiedVertex::solid([x1, y0], color, white_uv, clip_rect),
                    UnifiedVertex::solid([x0, y1], color, white_uv, clip_rect),
                    UnifiedVertex::solid([x1, y1], color, white_uv, clip_rect),
                ]);
                indices.extend([base, base + 1, base + 2, base + 2, base + 1, base + 3]);
            } else {
                Self::tessellate_rounded_rect_paint(
                    x0,
                    y0,
                    x1,
                    y1,
                    [
                        rect.corner_radii.top_left * scale_factor,
                        rect.corner_radii.top_right * scale_factor,
                        rect.corner_radii.bottom_right * scale_factor,
                        rect.corner_radii.bottom_left * scale_factor,
                    ],
                    paint,
                    scale_factor,
                    white_uv,
                    clip_rect,
                    vertices,
                    rounded_vertices,
                    indices,
                );
            }
        }

        if let Some(stroke) = &rect.stroke
            && !stroke.is_none()
        {
            let color = color_to_linear(stroke.color);
            let width = stroke.width * scale_factor;

            let has_radius = rect.corner_radii.top_left > 0.0
                || rect.corner_radii.top_right > 0.0
                || rect.corner_radii.bottom_left > 0.0
                || rect.corner_radii.bottom_right > 0.0;

            if has_radius {
                let radii = [
                    rect.corner_radii.top_left * scale_factor,
                    rect.corner_radii.top_right * scale_factor,
                    rect.corner_radii.bottom_right * scale_factor,
                    rect.corner_radii.bottom_left * scale_factor,
                ];
                Self::tessellate_rounded_rect_stroke(
                    x0,
                    y0,
                    x1,
                    y1,
                    radii,
                    width,
                    color,
                    rounded_vertices,
                    indices,
                );
            } else {
                self.tessellate_line_segment(
                    x0, y0, x1, y0, width, color, white_uv, clip_rect, vertices, indices,
                );
                self.tessellate_line_segment(
                    x1, y0, x1, y1, width, color, white_uv, clip_rect, vertices, indices,
                );
                self.tessellate_line_segment(
                    x1, y1, x0, y1, width, color, white_uv, clip_rect, vertices, indices,
                );
                self.tessellate_line_segment(
                    x0, y1, x0, y0, width, color, white_uv, clip_rect, vertices, indices,
                );
            }
        }
    }

    /// Tessellate a rounded rectangle fill with a [`Paint`] (solid or gradient).
    ///
    /// For solid paints this falls through to the fast vertex-color path.
    /// For gradients, every emitted vertex samples the paint at its position,
    /// baking the gradient into per-vertex colors. This works without any
    /// shader plumbing because the existing fragment shader already
    /// barycentrically interpolates the per-vertex `color` attribute.
    ///
    /// Linear gradients are well-approximated by perimeter sampling (the
    /// per-vertex colors interpolate linearly along the gradient axis).
    /// Radial gradients need denser sampling — especially when the gradient
    /// centre falls outside the rect (CSS-style off-box centres). The
    /// implementation subdivides the rect into a 16×16 grid for radial
    /// gradients so the bright/dark gradient features are captured at
    /// vertex granularity.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tessellate_rounded_rect_paint(
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radii: [f32; 4],
        paint: &Paint,
        scale_factor: f32,
        white_uv: [f32; 2],
        clip_rect: [f32; 4],
        vertices: &mut Vec<UnifiedVertex>,
        rounded_vertices: &mut Vec<RoundedRectVertex>,
        indices: &mut Vec<u32>,
    ) {
        if let Paint::Solid(color) = paint {
            Self::tessellate_rounded_rect_fill(
                x0,
                y0,
                x1,
                y1,
                radii,
                color_to_linear(*color),
                rounded_vertices,
                indices,
            );
            return;
        }

        // Sharp-corner gradients can stay on the common vertex path. Linear
        // gradients are exact over a two-triangle quad because the sampled
        // color is an affine function of position; radial gradients still need
        // a grid because their color field is curved.
        let has_radius = radii[0] > 0.0 || radii[1] > 0.0 || radii[2] > 0.0 || radii[3] > 0.0;
        if !has_radius && !matches!(paint, Paint::Solid(_)) {
            Self::tessellate_rect_gradient(
                x0,
                y0,
                x1,
                y1,
                paint,
                scale_factor,
                white_uv,
                clip_rect,
                vertices,
                indices,
            );
            return;
        }

        let cells = if matches!(paint, Paint::RadialGradient { .. }) {
            64
        } else {
            1
        };
        Self::tessellate_sdf_rounded_rect_grid_with_color(
            x0,
            y0,
            x1,
            y1,
            radii,
            rounded_vertices,
            indices,
            cells,
            RoundedRectVertex::SDF_ROUNDED_FILL,
            0.0,
            |point| sample_paint_at_box(paint, point[0], point[1], x0, y0, x1, y1, scale_factor),
        );
    }

    /// Tessellate a sharp-corner gradient rect. Linear gradients use a single
    /// quad because GPU barycentric interpolation is exact for affine color
    /// fields. Radial gradients use a grid because their color field is curved.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tessellate_rect_gradient(
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        paint: &Paint,
        scale_factor: f32,
        white_uv: [f32; 2],
        clip_rect: [f32; 4],
        vertices: &mut Vec<UnifiedVertex>,
        indices: &mut Vec<u32>,
    ) {
        if matches!(paint, Paint::LinearGradient { .. }) {
            let base = vertices.len() as u32;
            vertices.extend([
                UnifiedVertex::solid(
                    [x0, y0],
                    sample_paint_at_box(paint, x0, y0, x0, y0, x1, y1, scale_factor),
                    white_uv,
                    clip_rect,
                ),
                UnifiedVertex::solid(
                    [x1, y0],
                    sample_paint_at_box(paint, x1, y0, x0, y0, x1, y1, scale_factor),
                    white_uv,
                    clip_rect,
                ),
                UnifiedVertex::solid(
                    [x0, y1],
                    sample_paint_at_box(paint, x0, y1, x0, y0, x1, y1, scale_factor),
                    white_uv,
                    clip_rect,
                ),
                UnifiedVertex::solid(
                    [x1, y1],
                    sample_paint_at_box(paint, x1, y1, x0, y0, x1, y1, scale_factor),
                    white_uv,
                    clip_rect,
                ),
            ]);
            indices.extend([base, base + 1, base + 2, base + 2, base + 1, base + 3]);
            return;
        }

        // 64×64 cells = 65×65 = 4225 vertices and 8192 triangles. Densely
        // sampled enough that bilinear interpolation between vertices is
        // visually indistinguishable from the analytic gradient at any
        // viewport scale up to ~4K. Cheaper than a custom shader pipeline
        // and cleanly composes with the existing per-vertex colour path.
        const CELLS: u32 = 64;
        let base = vertices.len() as u32;
        for j in 0..=CELLS {
            for i in 0..=CELLS {
                let u = i as f32 / CELLS as f32;
                let v = j as f32 / CELLS as f32;
                let px = x0 + (x1 - x0) * u;
                let py = y0 + (y1 - y0) * v;
                let color = sample_paint_at_box(paint, px, py, x0, y0, x1, y1, scale_factor);
                vertices.push(UnifiedVertex::solid([px, py], color, white_uv, clip_rect));
            }
        }
        let stride = CELLS + 1;
        for j in 0..CELLS {
            for i in 0..CELLS {
                let tl = base + j * stride + i;
                let tr = tl + 1;
                let bl = base + (j + 1) * stride + i;
                let br = bl + 1;
                indices.extend([tl, tr, bl, bl, tr, br]);
            }
        }
    }

    /// Tessellate a rounded rectangle fill.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tessellate_rounded_rect_fill(
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radii: [f32; 4],
        color: [f32; 4],
        vertices: &mut Vec<RoundedRectVertex>,
        indices: &mut Vec<u32>,
    ) {
        Self::tessellate_rounded_rect_fill_with_color(
            x0,
            y0,
            x1,
            y1,
            radii,
            vertices,
            indices,
            |_| color,
        );
    }

    /// Tessellate a rounded rectangle fill using shader-side SDF coverage.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tessellate_rounded_rect_fill_with_color(
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radii: [f32; 4],
        vertices: &mut Vec<RoundedRectVertex>,
        indices: &mut Vec<u32>,
        mut color_at: impl FnMut([f32; 2]) -> [f32; 4],
    ) {
        Self::tessellate_sdf_rounded_rect_grid_with_color(
            x0,
            y0,
            x1,
            y1,
            radii,
            vertices,
            indices,
            1,
            RoundedRectVertex::SDF_ROUNDED_FILL,
            0.0,
            &mut color_at,
        );
    }

    /// Emit a screen-space grid masked by an analytic rounded-rect SDF in the
    /// fragment shader. Solid fills and strokes use one cell; gradients use a
    /// dense grid so vertex-color interpolation still captures radial detail.
    #[allow(clippy::too_many_arguments)]
    fn tessellate_sdf_rounded_rect_grid_with_color(
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radii: [f32; 4],
        vertices: &mut Vec<RoundedRectVertex>,
        indices: &mut Vec<u32>,
        cells: u32,
        sdf_kind: f32,
        stroke_width: f32,
        mut color_at: impl FnMut([f32; 2]) -> [f32; 4],
    ) {
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let cells = cells.max(1);
        let left = x0 - SDF_ROUNDED_RECT_PADDING;
        let top = y0 - SDF_ROUNDED_RECT_PADDING;
        let right = x1 + SDF_ROUNDED_RECT_PADDING;
        let bottom = y1 + SDF_ROUNDED_RECT_PADDING;
        let sdf_rect = [x0, y0, x1, y1];

        let base = vertices.len() as u32;
        for j in 0..=cells {
            for i in 0..=cells {
                let u = i as f32 / cells as f32;
                let v = j as f32 / cells as f32;
                let px = left + (right - left) * u;
                let py = top + (bottom - top) * v;
                vertices.push(RoundedRectVertex::rounded_rect(
                    [px, py],
                    color_at([px, py]),
                    sdf_rect,
                    radii,
                    sdf_kind,
                    stroke_width,
                ));
            }
        }

        let stride = cells + 1;
        for j in 0..cells {
            for i in 0..cells {
                let tl = base + j * stride + i;
                let tr = tl + 1;
                let bl = base + (j + 1) * stride + i;
                let br = bl + 1;
                indices.extend([tl, tr, bl, bl, tr, br]);
            }
        }
    }

    /// Tessellate a rounded-rectangle stroke as a screen-space quad masked by
    /// shader-side SDF coverage. The stroke is inside the requested rounded
    /// perimeter, with analytic alpha ramps on both outer and inner edges.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tessellate_rounded_rect_stroke(
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radii: [f32; 4],
        stroke_width: f32,
        color: [f32; 4],
        vertices: &mut Vec<RoundedRectVertex>,
        indices: &mut Vec<u32>,
    ) {
        if stroke_width <= 0.0 || x1 <= x0 || y1 <= y0 {
            return;
        }

        Self::tessellate_sdf_rounded_rect_grid_with_color(
            x0,
            y0,
            x1,
            y1,
            radii,
            vertices,
            indices,
            1,
            RoundedRectVertex::SDF_ROUNDED_STROKE,
            stroke_width,
            |_| color,
        );
    }

    #[cfg(test)]
    pub(in super::super) fn build_rounded_rect_perimeter(key: RoundedRectKey) -> Vec<[f32; 2]> {
        let width = key.width();
        let height = key.height();
        let [
            top_left_radius,
            top_right_radius,
            bottom_right_radius,
            bottom_left_radius,
        ] = key.radii();
        let mut perimeter_vertices = Vec::new();

        Self::push_corner_points(
            &mut perimeter_vertices,
            top_left_radius,
            top_left_radius,
            top_left_radius,
            std::f32::consts::PI,
        );
        Self::push_corner_points(
            &mut perimeter_vertices,
            width - top_right_radius,
            top_right_radius,
            top_right_radius,
            std::f32::consts::PI * 1.5,
        );
        Self::push_corner_points(
            &mut perimeter_vertices,
            width - bottom_right_radius,
            height - bottom_right_radius,
            bottom_right_radius,
            0.0,
        );
        Self::push_corner_points(
            &mut perimeter_vertices,
            bottom_left_radius,
            height - bottom_left_radius,
            bottom_left_radius,
            std::f32::consts::FRAC_PI_2,
        );

        perimeter_vertices
    }

    #[cfg(test)]
    fn push_corner_points(
        perimeter_vertices: &mut Vec<[f32; 2]>,
        cx: f32,
        cy: f32,
        radius: f32,
        start_angle: f32,
    ) {
        if radius > 0.5 {
            let segments = segments_for_radius(radius).max(4);
            for i in 0..=segments {
                let angle =
                    start_angle + (i as f32 / segments as f32) * std::f32::consts::FRAC_PI_2;
                perimeter_vertices.push([cx + radius * angle.cos(), cy + radius * angle.sin()]);
            }
        } else {
            perimeter_vertices.push([cx, cy]);
        }
    }

    /// Tessellate a circle.
    pub(in super::super) fn tessellate_circle(
        &self,
        circle: &CirclePrimitive,
        white_uv: [f32; 2],
        scale_factor: f32,
        clip_rect: [f32; 4],
        vertices: &mut Vec<UnifiedVertex>,
        indices: &mut Vec<u32>,
    ) {
        let cx = circle.center.x * scale_factor;
        let cy = circle.center.y * scale_factor;
        let rx = circle.radius_x * scale_factor;
        let ry = circle.radius_y * scale_factor;

        if let Some(fill) = circle.fill
            && !fill.is_transparent()
        {
            let color = color_to_linear(fill);
            self.tessellate_circle_fill(
                cx, cy, rx, ry, color, white_uv, clip_rect, vertices, indices,
            );
        }

        if let Some(stroke) = &circle.stroke
            && !stroke.is_none()
        {
            let color = color_to_linear(stroke.color);
            let width = stroke.width * scale_factor;
            self.tessellate_circle_stroke(
                cx, cy, rx, ry, width, color, white_uv, clip_rect, vertices, indices,
            );
        }
    }

    /// Tessellate a filled circle with feathering.
    #[allow(clippy::too_many_arguments)]
    fn tessellate_circle_fill(
        &self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        color: [f32; 4],
        white_uv: [f32; 2],
        clip_rect: [f32; 4],
        vertices: &mut Vec<UnifiedVertex>,
        indices: &mut Vec<u32>,
    ) {
        let max_radius = rx.max(ry);
        let segments = segments_for_radius(max_radius);

        let mut transparent = color;
        transparent[3] = 0.0;

        let base = vertices.len() as u32;

        vertices.push(UnifiedVertex::solid([cx, cy], color, white_uv, clip_rect));

        let half_feather = FEATHERING * 0.5;
        let inner_radii = [rx - half_feather, ry - half_feather];
        let outer_radii = [rx + half_feather, ry + half_feather];

        for i in 0..segments {
            let angle = (i as f32 / segments as f32) * std::f32::consts::TAU;
            let (cos_a, sin_a) = (angle.cos(), angle.sin());

            vertices.push(UnifiedVertex::solid(
                [cx + inner_radii[0] * cos_a, cy + inner_radii[1] * sin_a],
                color,
                white_uv,
                clip_rect,
            ));

            vertices.push(UnifiedVertex::solid(
                [cx + outer_radii[0] * cos_a, cy + outer_radii[1] * sin_a],
                transparent,
                white_uv,
                clip_rect,
            ));
        }

        for i in 0..segments {
            let next = (i + 1) % segments;
            let inner_i = base + 1 + i * 2;
            let inner_next = base + 1 + next * 2;
            indices.extend([base, inner_i, inner_next]);
        }

        for i in 0..segments {
            let next = (i + 1) % segments;
            let inner_i = base + 1 + i * 2;
            let outer_i = base + 2 + i * 2;
            let inner_next = base + 1 + next * 2;
            let outer_next = base + 2 + next * 2;
            indices.extend([
                inner_i, outer_i, inner_next, inner_next, outer_i, outer_next,
            ]);
        }
    }

    /// Tessellate a circle stroke with feathering.
    #[allow(clippy::too_many_arguments)]
    fn tessellate_circle_stroke(
        &self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        width: f32,
        color: [f32; 4],
        white_uv: [f32; 2],
        clip_rect: [f32; 4],
        vertices: &mut Vec<UnifiedVertex>,
        indices: &mut Vec<u32>,
    ) {
        let max_radius = rx.max(ry);
        let segments = segments_for_radius(max_radius);

        let mut transparent = color;
        transparent[3] = 0.0;

        let half_width = width / 2.0;
        let half_feather = FEATHERING * 0.5;

        let outer_feather_radii = [
            rx + half_width + half_feather,
            ry + half_width + half_feather,
        ];
        let outer_edge_radii = [
            rx + half_width - half_feather,
            ry + half_width - half_feather,
        ];
        let inner_edge_radii = [
            (rx - half_width + half_feather).max(0.0),
            (ry - half_width + half_feather).max(0.0),
        ];
        let inner_feather_radii = [
            (rx - half_width - half_feather).max(0.0),
            (ry - half_width - half_feather).max(0.0),
        ];

        let base = vertices.len() as u32;

        for i in 0..segments {
            let angle = (i as f32 / segments as f32) * std::f32::consts::TAU;
            let (cos_a, sin_a) = (angle.cos(), angle.sin());

            vertices.push(UnifiedVertex::solid(
                [
                    cx + outer_feather_radii[0] * cos_a,
                    cy + outer_feather_radii[1] * sin_a,
                ],
                transparent,
                white_uv,
                clip_rect,
            ));
            vertices.push(UnifiedVertex::solid(
                [
                    cx + outer_edge_radii[0] * cos_a,
                    cy + outer_edge_radii[1] * sin_a,
                ],
                color,
                white_uv,
                clip_rect,
            ));
            vertices.push(UnifiedVertex::solid(
                [
                    cx + inner_edge_radii[0] * cos_a,
                    cy + inner_edge_radii[1] * sin_a,
                ],
                color,
                white_uv,
                clip_rect,
            ));
            vertices.push(UnifiedVertex::solid(
                [
                    cx + inner_feather_radii[0] * cos_a,
                    cy + inner_feather_radii[1] * sin_a,
                ],
                transparent,
                white_uv,
                clip_rect,
            ));
        }

        for i in 0..segments {
            let next = (i + 1) % segments;
            let current_ring = [
                base + i * 4,
                base + i * 4 + 1,
                base + i * 4 + 2,
                base + i * 4 + 3,
            ];
            let next_ring = [
                base + next * 4,
                base + next * 4 + 1,
                base + next * 4 + 2,
                base + next * 4 + 3,
            ];

            indices.extend([
                current_ring[0],
                current_ring[1],
                next_ring[1],
                current_ring[0],
                next_ring[1],
                next_ring[0],
            ]);
            indices.extend([
                current_ring[1],
                current_ring[2],
                next_ring[2],
                current_ring[1],
                next_ring[2],
                next_ring[1],
            ]);
            indices.extend([
                current_ring[2],
                current_ring[3],
                next_ring[3],
                current_ring[2],
                next_ring[3],
                next_ring[2],
            ]);
        }
    }

    /// Tessellate a line.
    /// Tessellate a `LinePrimitive` into the line-AA pipeline.
    ///
    /// Emits 6 vertices per segment (two ribbons sharing a centerline) plus
    /// 12 indices. Coverage is computed shader-side via a 1-D Gaussian LUT
    /// sampled by interpolated perpendicular distance — no extruded
    /// transparent feather band. Butt caps only; round / square caps are a
    /// Phase 3C follow-up.
    ///
    /// Sub-pixel widths render at correct fractional coverage thanks to
    /// the LUT, modulo a small bias at the centerline that the
    /// double-erf-difference formulation in Phase 3C.3 will eliminate.
    pub(in super::super) fn tessellate_line_aa(
        line: &LinePrimitive,
        scale_factor: f32,
        line_aa_vertices: &mut Vec<LineAAVertex>,
        indices: &mut Vec<u32>,
    ) {
        if line.stroke.is_none() {
            return;
        }
        profiling::scope!("shapes::tessellate_line_aa");

        let color = color_to_linear(line.stroke.color);
        let half_width = (line.stroke.width * scale_factor) * 0.5;

        // Resolve to world space first via the per-primitive transform.
        // Identity transform is a no-op so existing scenes behave identically.
        // See ADR-003 (C1 Phase 5).
        let world_start = line.world_start();
        let world_end = line.world_end();
        let x0 = world_start.x * scale_factor;
        let y0 = world_start.y * scale_factor;
        let x1 = world_end.x * scale_factor;
        let y1 = world_end.y * scale_factor;

        let dx = x1 - x0;
        let dy = y1 - y0;
        let len_sq = dx.mul_add(dx, dy * dy);
        if len_sq < 1e-6 {
            return;
        }
        let len = len_sq.sqrt();
        let inv_len = 1.0 / len;

        // Unit tangent (along the line) and unit perpendicular. Y-down
        // screen: rotating tangent (dx, dy) by 90 degrees yields (-dy, dx).
        let tx = dx * inv_len;
        let ty = dy * inv_len;
        let ux = -ty;
        let uy = tx;

        // No dash → one ribbon spanning the whole segment.
        let Some(dash) = line.dash else {
            Self::emit_line_aa_segment(
                line_aa_vertices,
                indices,
                x0,
                y0,
                x1,
                y1,
                ux,
                uy,
                half_width,
                color,
            );
            return;
        };

        let dash_len = dash.dash * scale_factor;
        let gap_len = dash.gap * scale_factor;
        let period = dash_len + gap_len;
        // Fall back to a solid stroke when the dash pattern would degenerate
        // to a no-op (zero or negative cycle) or to a continuous fill (zero
        // gap is the same as solid).
        if dash_len <= 0.0 || period <= 0.0 || dash.is_solid() {
            Self::emit_line_aa_segment(
                line_aa_vertices,
                indices,
                x0,
                y0,
                x1,
                y1,
                ux,
                uy,
                half_width,
                color,
            );
            return;
        }

        let scaled_offset = dash.offset * scale_factor;
        // Normalize the offset into [0, period) so the dash phase is
        // identical regardless of how many cycles the user dialed in.
        let phase = scaled_offset.rem_euclid(period);
        // Walk by integer dash index to keep clippy::while_float happy
        // and to avoid accumulating drift across many cycles. The first
        // dash starts at `-phase` along the line; subsequent dashes are
        // exactly `period` further along, which is what an integer
        // index multiplied by `period` reproduces.
        let max_dashes = (((len + phase) / period).ceil() as i32).max(0) + 1;
        for i in 0..max_dashes {
            let t = -phase + f32::from(i16::try_from(i).unwrap_or(i16::MAX)) * period;
            if t >= len {
                break;
            }
            let dash_start = t.max(0.0);
            let dash_end = (t + dash_len).min(len);
            if dash_end > dash_start + 1e-4 {
                let sx = x0 + tx * dash_start;
                let sy = y0 + ty * dash_start;
                let ex = x0 + tx * dash_end;
                let ey = y0 + ty * dash_end;
                Self::emit_line_aa_segment(
                    line_aa_vertices,
                    indices,
                    sx,
                    sy,
                    ex,
                    ey,
                    ux,
                    uy,
                    half_width,
                    color,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_line_aa_segment(
        line_aa_vertices: &mut Vec<LineAAVertex>,
        indices: &mut Vec<u32>,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        ux: f32,
        uy: f32,
        half_width: f32,
        color: [f32; 4],
    ) {
        let perp_outer = half_width + LINE_AA_LUT_RANGE;
        // Deep-inside cap distance: any value below `-LUT_RANGE` clamps to
        // LUT entry 0 (coverage 1.0). The shader does `0.5 + d / (2 * RANGE)`
        // then clamps to `[0, 1]`, so `-LUT_RANGE - 1.0` is far inside the
        // saturated end of the LUT and works for butt caps where the quad
        // doesn't extend past the geometric endpoint.
        let deep_inside_cap = -LINE_AA_LUT_RANGE - 1.0;

        let base = line_aa_vertices.len() as u32;

        // 6 vertices: (start, end) × (outer_neg, center, outer_pos).
        // d_perp at outer skirts is +LUT_RANGE; at centerline is -half_width.
        // Linear interpolation across the quad passes through 0 at the
        // geometric perpendicular edge — the LUT then turns that into a
        // Gaussian coverage falloff.
        line_aa_vertices.extend([
            LineAAVertex::opaque(
                [x0 + ux * perp_outer, y0 + uy * perp_outer],
                color,
                LINE_AA_LUT_RANGE,
                deep_inside_cap,
                deep_inside_cap,
            ),
            LineAAVertex::opaque(
                [x0, y0],
                color,
                -half_width,
                deep_inside_cap,
                deep_inside_cap,
            ),
            LineAAVertex::opaque(
                [x0 - ux * perp_outer, y0 - uy * perp_outer],
                color,
                LINE_AA_LUT_RANGE,
                deep_inside_cap,
                deep_inside_cap,
            ),
            LineAAVertex::opaque(
                [x1 + ux * perp_outer, y1 + uy * perp_outer],
                color,
                LINE_AA_LUT_RANGE,
                deep_inside_cap,
                deep_inside_cap,
            ),
            LineAAVertex::opaque(
                [x1, y1],
                color,
                -half_width,
                deep_inside_cap,
                deep_inside_cap,
            ),
            LineAAVertex::opaque(
                [x1 - ux * perp_outer, y1 - uy * perp_outer],
                color,
                LINE_AA_LUT_RANGE,
                deep_inside_cap,
                deep_inside_cap,
            ),
        ]);

        // Two ribbons (negative perp side, positive perp side), 2 tris each.
        // Indices below the base of the line-AA buffer are local — the
        // dispatch loop binds the LineAA vertex buffer when consuming
        // batches tagged `GeometryPipeline::LineAA`, so vertex indexing is
        // relative to that buffer, not the unified one.
        indices.extend([
            base,
            base + 1,
            base + 4,
            base,
            base + 4,
            base + 3,
            base + 1,
            base + 2,
            base + 5,
            base + 1,
            base + 5,
            base + 4,
        ]);
    }

    /// Tessellate a line segment with the old geometric feather. Kept
    /// while path strokes still use the unified pipeline; removed when
    /// path-stroke AA migrates to LineAA / PathAA in a follow-up phase.
    #[allow(clippy::too_many_arguments, dead_code)]
    pub(in super::super) fn tessellate_line_segment(
        &self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        width: f32,
        color: [f32; 4],
        white_uv: [f32; 2],
        clip_rect: [f32; 4],
        vertices: &mut Vec<UnifiedVertex>,
        indices: &mut Vec<u32>,
    ) {
        let mut transparent = color;
        transparent[3] = 0.0;

        let half_width = width / 2.0;
        let half_feather = FEATHERING * 0.5;

        let dx = x1 - x0;
        let dy = y1 - y0;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 0.001 {
            return;
        }

        let ux = -dy / len;
        let uy = dx / len;

        let inner_offset = half_width - half_feather;
        let outer_offset = half_width + half_feather;

        let base = vertices.len() as u32;

        vertices.push(UnifiedVertex::solid(
            [x0 + ux * outer_offset, y0 + uy * outer_offset],
            transparent,
            white_uv,
            clip_rect,
        ));
        vertices.push(UnifiedVertex::solid(
            [x0 + ux * inner_offset, y0 + uy * inner_offset],
            color,
            white_uv,
            clip_rect,
        ));
        vertices.push(UnifiedVertex::solid(
            [x0 - ux * inner_offset, y0 - uy * inner_offset],
            color,
            white_uv,
            clip_rect,
        ));
        vertices.push(UnifiedVertex::solid(
            [x0 - ux * outer_offset, y0 - uy * outer_offset],
            transparent,
            white_uv,
            clip_rect,
        ));

        vertices.push(UnifiedVertex::solid(
            [x1 + ux * outer_offset, y1 + uy * outer_offset],
            transparent,
            white_uv,
            clip_rect,
        ));
        vertices.push(UnifiedVertex::solid(
            [x1 + ux * inner_offset, y1 + uy * inner_offset],
            color,
            white_uv,
            clip_rect,
        ));
        vertices.push(UnifiedVertex::solid(
            [x1 - ux * inner_offset, y1 - uy * inner_offset],
            color,
            white_uv,
            clip_rect,
        ));
        vertices.push(UnifiedVertex::solid(
            [x1 - ux * outer_offset, y1 - uy * outer_offset],
            transparent,
            white_uv,
            clip_rect,
        ));

        indices.extend([base, base + 1, base + 5, base, base + 5, base + 4]);
        indices.extend([base + 1, base + 2, base + 6, base + 1, base + 6, base + 5]);
        indices.extend([base + 2, base + 3, base + 7, base + 2, base + 7, base + 6]);
    }
}
