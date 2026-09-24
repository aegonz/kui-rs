//! Path and shadow tessellation for the unified renderer.
//!
//! Drop-shadow primitives route through either a rounded SDF fill (outset)
//! or a rounded inset-mask quad (inset). Path primitives go through Lyon
//! into the PathAA pipeline (default) or the legacy unified-feather
//! pipeline (`tessellate_path`, kept for tests). Lyon helpers and
//! mesh-edge anti-aliasing utilities live here because every caller is in
//! this file. The trailing free functions (`inset_shadow_*` and
//! `emit_inset_shadow_quad`) are private helpers used exclusively by
//! `tessellate_inset_shadow_into`.

use std::collections::HashMap;

use lyon_tessellation::math::point as lyon_point;
use lyon_tessellation::path::Path as LyonPath;
use lyon_tessellation::{
    BuffersBuilder, FillOptions, FillRule as LyonFillRule, FillTessellator, LineCap as LyonLineCap,
    LineJoin as LyonLineJoin, StrokeOptions, StrokeTessellator, VertexBuffers,
};

use crate::render::{FillRule, PathCommand, PathPrimitive, ShadowPrimitive};
use crate::style::{Color, LineCap, LineJoin, Stroke};

use super::super::super::tessellation::{FEATHERING, color_to_linear};
use super::super::super::types::{PathAAVertex, RoundedRectVertex, UnifiedVertex};
use super::super::UnifiedRenderer;

use super::base::{
    AA_SCRATCH, MeshBoundaryEdge, PATH_AA_BOUNDARY_D, PATH_AA_INSIDE_D, PATH_AA_OUTER_D,
    PATH_AA_PADDING, PATH_AA_SCRATCH, SDF_ROUNDED_RECT_PADDING, VectorRasterizationPolicy,
};

impl UnifiedRenderer {
    /// Tessellate a box shadow.
    ///
    /// Three regimes:
    /// - **Sharp ring / hard shadow** (outset, `blur_radius < 1`): render as
    ///   a filled rounded rect at `bounds.outset(spread)` with the shadow
    ///   color. Source rect's own fill paints over the inner area, so this
    ///   composes into a clean ring/halo when emitted *before* the source.
    /// - **Blurred shadow** (outset, `blur_radius >= 1`): normal
    ///   `RenderContext` emission routes this through a separable Gaussian
    ///   blur group before this primitive is reached. Direct `ShadowPrimitive`
    ///   callers still get the legacy alpha-attenuated fallback here.
    /// - **Inset shadow**: render as a rounded SDF ring just inside the source
    ///   rect. Frame thickness = `max(blur+spread, 1)` in physical pixels;
    ///   alpha attenuated by blur as for outset.
    ///   Offset shifts which edges paint (positive offset_y emphasizes the
    ///   top edge — i.e. a top highlight for `inset 0 1 0 white`).
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn tessellate_shadow(
        &mut self,
        shadow: &ShadowPrimitive,
        white_uv: [f32; 2],
        scale_factor: f32,
        clip_rect: [f32; 4],
        vertices: &mut Vec<UnifiedVertex>,
        rounded_vertices: &mut Vec<RoundedRectVertex>,
        indices: &mut Vec<u32>,
    ) {
        if shadow.shadow.is_none() {
            return;
        }
        if shadow.shadow.inset {
            Self::tessellate_inset_shadow_into(shadow, scale_factor, rounded_vertices, indices);
            return;
        }

        let s = shadow.shadow;
        // Resolve to world space first via the per-primitive transform
        // (ADR-003 / C1 Phase 5). Identity transform is a no-op.
        let bounds = shadow.world_bounds();

        // Shadow box: offset, then outset by spread.
        let off_x = s.offset_x;
        let off_y = s.offset_y;
        let spread = s.spread_radius;

        let x0 = (bounds.left() + off_x - spread) * scale_factor;
        let y0 = (bounds.top() + off_y - spread) * scale_factor;
        let x1 = (bounds.right() + off_x + spread) * scale_factor;
        let y1 = (bounds.bottom() + off_y + spread) * scale_factor;

        if x1 <= x0 || y1 <= y0 {
            return;
        }

        // Inflate corner radii to track the spread.
        let inflate = (spread.max(0.0)) * scale_factor;
        let radii = [
            (shadow.corner_radii.top_left * scale_factor + inflate).max(0.0),
            (shadow.corner_radii.top_right * scale_factor + inflate).max(0.0),
            (shadow.corner_radii.bottom_right * scale_factor + inflate).max(0.0),
            (shadow.corner_radii.bottom_left * scale_factor + inflate).max(0.0),
        ];

        // For blurred shadows, attenuate alpha as a placeholder for proper
        // Gaussian blur. Real blur is tracked as follow-up GPU work.
        let blur_attenuation = if s.blur_radius >= 1.0 {
            1.0 / (1.0 + s.blur_radius / 8.0)
        } else {
            1.0
        };
        let attenuated = Color {
            r: s.color.r,
            g: s.color.g,
            b: s.color.b,
            a: ((f32::from(s.color.a)) * blur_attenuation)
                .round()
                .clamp(0.0, 255.0) as u8,
        };

        if attenuated.is_transparent() {
            return;
        }

        let color = color_to_linear(attenuated);

        let has_radius = radii[0] > 0.0 || radii[1] > 0.0 || radii[2] > 0.0 || radii[3] > 0.0;

        if has_radius {
            Self::tessellate_rounded_rect_fill(
                x0,
                y0,
                x1,
                y1,
                radii,
                color,
                rounded_vertices,
                indices,
            );
        } else {
            let base = vertices.len() as u32;
            vertices.extend([
                UnifiedVertex::solid([x0, y0], color, white_uv, clip_rect),
                UnifiedVertex::solid([x1, y0], color, white_uv, clip_rect),
                UnifiedVertex::solid([x0, y1], color, white_uv, clip_rect),
                UnifiedVertex::solid([x1, y1], color, white_uv, clip_rect),
            ]);
            indices.extend([base, base + 1, base + 2, base + 2, base + 1, base + 3]);
        }
    }

    /// Render an inset shadow as a rounded ring that follows the source's
    /// `corner_radii` — matching CSS / SwiftUI / Flutter semantics where
    /// `box-shadow: inset` is clipped to the rounded shape. The outer
    /// perimeter traces the source rect at its source radii; the inner
    /// perimeter offsets inward per side by:
    /// `extent = max(blur + spread, 1)` plus the offset's contribution
    /// toward each edge (positive `offset_y` → thicker top, etc.). Inner
    /// corner radii follow CSS box-border-radius semantics, shrinking by
    /// the larger of the corner's two adjacent side thicknesses (uniform
    /// per-corner radius — we don't model elliptical inner corners).
    ///
    /// The emitted geometry is a single screen-space quad. The fragment
    /// shader applies outer and inner rounded-rect SDF coverage so both ring
    /// edges anti-alias like normal rounded fills and strokes.
    ///
    /// Blurred inset (`blur_radius >= 1`) keeps the alpha-attenuation
    /// approximation; real Gaussian blur for inset is tracked alongside
    /// the deferred rounded-mask shader.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tessellate_inset_shadow_into(
        shadow: &ShadowPrimitive,
        scale_factor: f32,
        vertices: &mut Vec<RoundedRectVertex>,
        indices: &mut Vec<u32>,
    ) {
        let s = shadow.shadow;
        // Resolve to world space first via the per-primitive transform
        // (ADR-003 / C1 Phase 5). Identity transform is a no-op.
        let bounds = shadow.world_bounds();

        let x0 = bounds.left() * scale_factor;
        let y0 = bounds.top() * scale_factor;
        let x1 = bounds.right() * scale_factor;
        let y1 = bounds.bottom() * scale_factor;
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let extent = (s.blur_radius + s.spread_radius.max(0.0)).max(1.0) * scale_factor;
        let off_x = s.offset_x * scale_factor;
        let off_y = s.offset_y * scale_factor;

        // Per-side thickness: base extent + offset pointing toward that side.
        // `inset 0 1 0` → off_y=1 → top thickness = extent+1, bottom = extent.
        let top = (extent + off_y.max(0.0)).max(0.0);
        let bottom = (extent + (-off_y).max(0.0)).max(0.0);
        let left = (extent + off_x.max(0.0)).max(0.0);
        let right = (extent + (-off_x).max(0.0)).max(0.0);

        if top <= 0.0 && bottom <= 0.0 && left <= 0.0 && right <= 0.0 {
            return;
        }

        let Some(color) = inset_shadow_attenuated_color(&s) else {
            return;
        };

        let half_w = (x1 - x0) * 0.5;
        let half_h = (y1 - y0) * 0.5;
        let (outer_radii, inner_radii) = inset_shadow_corner_radii(
            shadow.corner_radii,
            scale_factor,
            half_w,
            half_h,
            [top, right, bottom, left],
        );

        let inner_left_edge = x0 + left;
        let inner_top_edge = y0 + top;
        let inner_right_edge = x1 - right;
        let inner_bottom_edge = y1 - bottom;
        if inner_right_edge <= inner_left_edge || inner_bottom_edge <= inner_top_edge {
            Self::tessellate_rounded_rect_fill(
                x0,
                y0,
                x1,
                y1,
                outer_radii,
                color,
                vertices,
                indices,
            );
            return;
        }

        emit_inset_shadow_quad(
            vertices,
            indices,
            [x0, y0, x1, y1],
            outer_radii,
            [
                inner_left_edge,
                inner_top_edge,
                inner_right_edge,
                inner_bottom_edge,
            ],
            inner_radii,
            color,
        );
    }

    /// Tessellate a path through the derivative-based PathAA pipeline.
    ///
    /// Lyon tessellates fill and stroke into a triangle mesh; mesh vertices
    /// land in `path_aa_vertices` with `signed_distance = PATH_AA_INSIDE_D`
    /// so the shader's smoothstep saturates the interior to full coverage.
    /// The boundary-edge walk then emits an outward skirt for AA, with
    /// `signed_distance` ramping from `0` at the geometric edge to
    /// `+PATH_AA_PADDING` at the outer rim. Overlapping paths and sub-pixel
    /// vertex positions rasterize through `fwidth(d)` in the shader rather
    /// than baked into vertex alpha, fixing the cross-path double-feather
    /// and quantization artifacts of the previous geometric feather.
    pub(in super::super) fn tessellate_path_aa(
        path: &PathPrimitive,
        scale_factor: f32,
        path_aa_vertices: &mut Vec<PathAAVertex>,
        indices: &mut Vec<u32>,
    ) {
        if !path.has_drawable_segment() {
            return;
        }
        profiling::scope!("shapes::tessellate_path_aa");

        let policy = VectorRasterizationPolicy::for_scale_factor(scale_factor);
        let lyon_path = Self::build_lyon_path(path, scale_factor);

        PATH_AA_SCRATCH.with(|scratch_cell| {
            let mut scratch_guard = scratch_cell.borrow_mut();
            // Reborrow the `RefMut` so disjoint field access works across
            // the multi-stage borrow inside this closure.
            let scratch = &mut *scratch_guard;

            if let Some(fill) = path.fill
                && !fill.is_transparent()
            {
                profiling::scope!("shapes::tessellate_path_aa::fill");
                let color = color_to_linear(fill);
                scratch.geometry.vertices.clear();
                scratch.geometry.indices.clear();
                let options = Self::lyon_fill_options(path.fill_rule, policy);
                let result = scratch.fill_tessellator.tessellate_path(
                    &lyon_path,
                    &options,
                    &mut BuffersBuilder::new(
                        &mut scratch.geometry,
                        |vertex: lyon_tessellation::FillVertex| {
                            let position = vertex.position();
                            [position.x, position.y]
                        },
                    ),
                );
                if result.is_ok() {
                    Self::emit_path_aa_geometry(
                        &scratch.geometry,
                        color,
                        path_aa_vertices,
                        indices,
                        &mut scratch.boundary_edges,
                    );
                }
            }

            if let Some(stroke) = &path.stroke
                && !stroke.is_none()
            {
                profiling::scope!("shapes::tessellate_path_aa::stroke");
                let color = color_to_linear(stroke.color);
                scratch.geometry.vertices.clear();
                scratch.geometry.indices.clear();
                let options = Self::lyon_stroke_options(stroke, scale_factor, policy);
                let result = scratch.stroke_tessellator.tessellate_path(
                    &lyon_path,
                    &options,
                    &mut BuffersBuilder::new(
                        &mut scratch.geometry,
                        |vertex: lyon_tessellation::StrokeVertex| {
                            let position = vertex.position();
                            [position.x, position.y]
                        },
                    ),
                );
                if result.is_ok() {
                    Self::emit_path_aa_geometry(
                        &scratch.geometry,
                        color,
                        path_aa_vertices,
                        indices,
                        &mut scratch.boundary_edges,
                    );
                }
            }
        });
    }

    fn emit_path_aa_geometry(
        geometry: &VertexBuffers<[f32; 2], u32>,
        color: [f32; 4],
        path_aa_vertices: &mut Vec<PathAAVertex>,
        indices: &mut Vec<u32>,
        boundary_edges: &mut HashMap<(u32, u32), MeshBoundaryEdge>,
    ) {
        if geometry.vertices.is_empty() || geometry.indices.is_empty() {
            return;
        }

        let mesh_base = path_aa_vertices.len() as u32;
        for position in &geometry.vertices {
            path_aa_vertices.push(PathAAVertex::new(*position, color, PATH_AA_INSIDE_D));
        }
        indices.extend(geometry.indices.iter().map(|index| mesh_base + index));

        Self::emit_path_aa_skirt(
            &geometry.vertices,
            &geometry.indices,
            color,
            path_aa_vertices,
            indices,
            boundary_edges,
        );
    }

    fn emit_path_aa_skirt(
        mesh_positions: &[[f32; 2]],
        mesh_indices: &[u32],
        color: [f32; 4],
        path_aa_vertices: &mut Vec<PathAAVertex>,
        indices: &mut Vec<u32>,
        boundary_edges: &mut HashMap<(u32, u32), MeshBoundaryEdge>,
    ) {
        profiling::scope!("shapes::emit_path_aa_skirt");
        boundary_edges.clear();
        boundary_edges.reserve(mesh_indices.len());
        for triangle in mesh_indices.chunks_exact(3) {
            let [a, b, c] = [triangle[0], triangle[1], triangle[2]];
            Self::track_mesh_edge(boundary_edges, a, b, c);
            Self::track_mesh_edge(boundary_edges, b, c, a);
            Self::track_mesh_edge(boundary_edges, c, a, b);
        }

        for edge in boundary_edges.values().filter(|edge| edge.count == 1) {
            let Some(&start) = mesh_positions.get(edge.start as usize) else {
                continue;
            };
            let Some(&end) = mesh_positions.get(edge.end as usize) else {
                continue;
            };
            let Some(&third) = mesh_positions.get(edge.third as usize) else {
                continue;
            };

            let [x0, y0] = start;
            let [x1, y1] = end;
            let dx = x1 - x0;
            let dy = y1 - y0;
            let len = dx.hypot(dy);
            if len < 0.001 {
                continue;
            }

            // Determine outward direction using the third (interior)
            // vertex: left_normal is the CCW rotation of the edge; if the
            // third vertex sits on the same side as left_normal we flip.
            let left_normal = [-dy / len, dx / len];
            let [tx, ty] = third;
            let side = dx * (ty - y0) - dy * (tx - x0);
            let outward_sign = if side > 0.0 { -1.0 } else { 1.0 };
            let outward = [
                left_normal[0] * outward_sign * PATH_AA_PADDING,
                left_normal[1] * outward_sign * PATH_AA_PADDING,
            ];

            let skirt_base = path_aa_vertices.len() as u32;
            path_aa_vertices.extend([
                PathAAVertex::new(start, color, PATH_AA_BOUNDARY_D),
                PathAAVertex::new(end, color, PATH_AA_BOUNDARY_D),
                PathAAVertex::new([x0 + outward[0], y0 + outward[1]], color, PATH_AA_OUTER_D),
                PathAAVertex::new([x1 + outward[0], y1 + outward[1]], color, PATH_AA_OUTER_D),
            ]);
            indices.extend([
                skirt_base,
                skirt_base + 1,
                skirt_base + 2,
                skirt_base + 2,
                skirt_base + 1,
                skirt_base + 3,
            ]);
        }
    }

    /// Tessellate a path through the legacy unified feather pipeline.
    ///
    /// Kept for tests and downstream code that still references the
    /// pre-PathAA path-tessellation entry point; production rendering
    /// routes `Primitive::Path` through `tessellate_path_aa` instead.
    #[allow(dead_code)]
    pub(in super::super) fn tessellate_path(
        &self,
        path: &PathPrimitive,
        white_uv: [f32; 2],
        scale_factor: f32,
        clip_rect: [f32; 4],
        vertices: &mut Vec<UnifiedVertex>,
        indices: &mut Vec<u32>,
    ) {
        Self::tessellate_path_into(path, white_uv, scale_factor, clip_rect, vertices, indices);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn tessellate_path_into(
        path: &PathPrimitive,
        white_uv: [f32; 2],
        scale_factor: f32,
        clip_rect: [f32; 4],
        vertices: &mut Vec<UnifiedVertex>,
        indices: &mut Vec<u32>,
    ) {
        if !path.has_drawable_segment() {
            return;
        }

        let policy = VectorRasterizationPolicy::for_scale_factor(scale_factor);
        let lyon_path = Self::build_lyon_path(path, scale_factor);
        let mut geometry = VertexBuffers::<UnifiedVertex, u32>::new();

        if let Some(fill) = path.fill
            && !fill.is_transparent()
        {
            let color = color_to_linear(fill);
            let mut tessellator = FillTessellator::new();
            let options = Self::lyon_fill_options(path.fill_rule, policy);
            let result = tessellator.tessellate_path(
                &lyon_path,
                &options,
                &mut BuffersBuilder::new(&mut geometry, |vertex: lyon_tessellation::FillVertex| {
                    let position = vertex.position();
                    UnifiedVertex::solid([position.x, position.y], color, white_uv, clip_rect)
                }),
            );

            if result.is_ok() {
                Self::append_antialiased_geometry(
                    &mut geometry,
                    policy,
                    white_uv,
                    clip_rect,
                    vertices,
                    indices,
                );
            }
        }

        if let Some(stroke) = &path.stroke
            && !stroke.is_none()
        {
            let color = color_to_linear(stroke.color);
            let mut tessellator = StrokeTessellator::new();
            let options = Self::lyon_stroke_options(stroke, scale_factor, policy);
            let result = tessellator.tessellate_path(
                &lyon_path,
                &options,
                &mut BuffersBuilder::new(
                    &mut geometry,
                    |vertex: lyon_tessellation::StrokeVertex| {
                        let position = vertex.position();
                        UnifiedVertex::solid([position.x, position.y], color, white_uv, clip_rect)
                    },
                ),
            );

            if result.is_ok() {
                Self::append_antialiased_geometry(
                    &mut geometry,
                    policy,
                    white_uv,
                    clip_rect,
                    vertices,
                    indices,
                );
            }
        }
    }

    pub(super) fn build_lyon_path(path: &PathPrimitive, scale_factor: f32) -> LyonPath {
        let mut builder = LyonPath::builder();
        let mut subpath_started = false;

        // C1 Phase 5(Path): commands are stored in LOCAL space.
        // Apply the per-primitive transform before multiplying by the
        // device `scale_factor`. Identity transform is a no-op so existing
        // scenes behave identically.
        let transform = path.transform;
        let transform_is_identity = transform.is_identity();
        let map_point = |p: crate::layout::Point| -> (f32, f32) {
            let world = if transform_is_identity {
                p
            } else {
                transform.transform_point(p)
            };
            (world.x * scale_factor, world.y * scale_factor)
        };

        for command in &path.commands {
            match *command {
                PathCommand::MoveTo(point) => {
                    if subpath_started {
                        builder.end(false);
                    }
                    let (x, y) = map_point(point);
                    builder.begin(lyon_point(x, y));
                    subpath_started = true;
                }
                PathCommand::LineTo(to) => {
                    let (x, y) = map_point(to);
                    if !subpath_started {
                        builder.begin(lyon_point(x, y));
                        subpath_started = true;
                    } else {
                        builder.line_to(lyon_point(x, y));
                    }
                }
                PathCommand::QuadTo(control, to) => {
                    let (cx, cy) = map_point(control);
                    let (tx, ty) = map_point(to);
                    if !subpath_started {
                        builder.begin(lyon_point(tx, ty));
                        subpath_started = true;
                    } else {
                        builder.quadratic_bezier_to(lyon_point(cx, cy), lyon_point(tx, ty));
                    }
                }
                PathCommand::CubicTo(control1, control2, to) => {
                    let (c1x, c1y) = map_point(control1);
                    let (c2x, c2y) = map_point(control2);
                    let (tx, ty) = map_point(to);
                    if !subpath_started {
                        builder.begin(lyon_point(tx, ty));
                        subpath_started = true;
                    } else {
                        builder.cubic_bezier_to(
                            lyon_point(c1x, c1y),
                            lyon_point(c2x, c2y),
                            lyon_point(tx, ty),
                        );
                    }
                }
                PathCommand::Close => {
                    if subpath_started {
                        builder.close();
                        subpath_started = false;
                    }
                }
            }
        }

        if subpath_started {
            builder.end(false);
        }

        builder.build()
    }

    fn append_geometry(
        geometry: &mut VertexBuffers<UnifiedVertex, u32>,
        vertices: &mut Vec<UnifiedVertex>,
        indices: &mut Vec<u32>,
    ) {
        let base = vertices.len() as u32;
        vertices.append(&mut geometry.vertices);
        indices.extend(geometry.indices.drain(..).map(|index| base + index));
    }

    fn append_antialiased_geometry(
        geometry: &mut VertexBuffers<UnifiedVertex, u32>,
        policy: VectorRasterizationPolicy,
        white_uv: [f32; 2],
        clip_rect: [f32; 4],
        vertices: &mut Vec<UnifiedVertex>,
        indices: &mut Vec<u32>,
    ) {
        // Pooled scratch buffers for the AA edge-feathering pass. These are
        // drained-and-empty after every call (`Vec::append` and `drain(..)`
        // both preserve capacity), so a thread-local pool turns a per-path
        // pair of allocations into one allocation per thread for the full
        // process lifetime. Path tessellation is on the per-primitive hot
        // path (every SVG, every line, every shape), so this matters.
        AA_SCRATCH.with(|cell| {
            let mut scratch = cell.borrow_mut();
            let (aa_vertices, aa_indices) = &mut *scratch;
            debug_assert!(aa_vertices.is_empty());
            debug_assert!(aa_indices.is_empty());

            Self::tessellate_mesh_edge_antialiasing(
                &geometry.vertices,
                &geometry.indices,
                policy.edge_feathering,
                white_uv,
                clip_rect,
                aa_vertices,
                aa_indices,
            );

            Self::append_geometry(geometry, vertices, indices);
            Self::append_local_geometry(aa_vertices, aa_indices, vertices, indices);

            debug_assert!(aa_vertices.is_empty());
            debug_assert!(aa_indices.is_empty());
        });
    }

    fn append_local_geometry(
        local_vertices: &mut Vec<UnifiedVertex>,
        local_indices: &mut Vec<u32>,
        vertices: &mut Vec<UnifiedVertex>,
        indices: &mut Vec<u32>,
    ) {
        let base = vertices.len() as u32;
        vertices.append(local_vertices);
        indices.extend(local_indices.drain(..).map(|index| base + index));
    }

    #[allow(clippy::too_many_arguments)]
    fn tessellate_mesh_edge_antialiasing(
        mesh_vertices: &[UnifiedVertex],
        mesh_indices: &[u32],
        edge_feathering: f32,
        white_uv: [f32; 2],
        clip_rect: [f32; 4],
        vertices: &mut Vec<UnifiedVertex>,
        indices: &mut Vec<u32>,
    ) {
        let mut boundary_edges = HashMap::with_capacity(mesh_indices.len());
        for triangle in mesh_indices.chunks_exact(3) {
            let [a, b, c] = [triangle[0], triangle[1], triangle[2]];
            Self::track_mesh_edge(&mut boundary_edges, a, b, c);
            Self::track_mesh_edge(&mut boundary_edges, b, c, a);
            Self::track_mesh_edge(&mut boundary_edges, c, a, b);
        }

        for edge in boundary_edges.values().filter(|edge| edge.count == 1) {
            let Some(start) = mesh_vertices.get(edge.start as usize) else {
                continue;
            };
            let Some(end) = mesh_vertices.get(edge.end as usize) else {
                continue;
            };
            let Some(third) = mesh_vertices.get(edge.third as usize) else {
                continue;
            };

            Self::tessellate_edge_antialiasing_band(
                *start,
                *end,
                *third,
                edge_feathering,
                white_uv,
                clip_rect,
                vertices,
                indices,
            );
        }
    }

    fn track_mesh_edge(
        edges: &mut HashMap<(u32, u32), MeshBoundaryEdge>,
        start: u32,
        end: u32,
        third: u32,
    ) {
        if start == end {
            return;
        }

        let key = if start < end {
            (start, end)
        } else {
            (end, start)
        };

        edges
            .entry(key)
            .and_modify(|edge| edge.count += 1)
            .or_insert(MeshBoundaryEdge {
                start,
                end,
                third,
                count: 1,
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn tessellate_edge_antialiasing_band(
        start: UnifiedVertex,
        end: UnifiedVertex,
        third: UnifiedVertex,
        edge_feathering: f32,
        white_uv: [f32; 2],
        clip_rect: [f32; 4],
        vertices: &mut Vec<UnifiedVertex>,
        indices: &mut Vec<u32>,
    ) {
        let [x0, y0] = start.position;
        let [x1, y1] = end.position;
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 0.001 {
            return;
        }

        let [tx, ty] = third.position;
        let side = dx * (ty - y0) - dy * (tx - x0);
        if side.abs() < 0.001 {
            return;
        }

        let left_normal = [-dy / len, dx / len];
        let outward_sign = if side > 0.0 { -1.0 } else { 1.0 };
        let edge_feathering = if edge_feathering.is_finite() && edge_feathering > 0.0 {
            edge_feathering
        } else {
            FEATHERING
        };
        let outward = [
            left_normal[0] * outward_sign * edge_feathering,
            left_normal[1] * outward_sign * edge_feathering,
        ];

        let mut transparent_start = start.color;
        transparent_start[3] = 0.0;
        let mut transparent_end = end.color;
        transparent_end[3] = 0.0;

        let base = vertices.len() as u32;
        vertices.extend([
            UnifiedVertex::solid(start.position, start.color, white_uv, clip_rect),
            UnifiedVertex::solid(end.position, end.color, white_uv, clip_rect),
            UnifiedVertex::solid(
                [x0 + outward[0], y0 + outward[1]],
                transparent_start,
                white_uv,
                clip_rect,
            ),
            UnifiedVertex::solid(
                [x1 + outward[0], y1 + outward[1]],
                transparent_end,
                white_uv,
                clip_rect,
            ),
        ]);
        indices.extend([base, base + 1, base + 2, base + 2, base + 1, base + 3]);
    }

    pub(super) fn lyon_fill_options(
        fill_rule: FillRule,
        policy: VectorRasterizationPolicy,
    ) -> FillOptions {
        FillOptions::default()
            .with_fill_rule(Self::lyon_fill_rule(fill_rule))
            .with_tolerance(policy.tolerance)
    }

    pub(super) const fn lyon_fill_rule(fill_rule: FillRule) -> LyonFillRule {
        match fill_rule {
            FillRule::NonZero => LyonFillRule::NonZero,
            FillRule::EvenOdd => LyonFillRule::EvenOdd,
        }
    }

    pub(super) fn lyon_stroke_options(
        stroke: &Stroke,
        scale_factor: f32,
        policy: VectorRasterizationPolicy,
    ) -> StrokeOptions {
        StrokeOptions::default()
            .with_tolerance(policy.tolerance)
            .with_line_width(stroke.width * scale_factor)
            .with_line_cap(Self::lyon_line_cap(stroke.line_cap))
            .with_line_join(Self::lyon_line_join(stroke.line_join))
            .with_miter_limit(stroke.miter_limit.max(1.0))
    }

    const fn lyon_line_cap(line_cap: LineCap) -> LyonLineCap {
        match line_cap {
            LineCap::Butt => LyonLineCap::Butt,
            LineCap::Round => LyonLineCap::Round,
            LineCap::Square => LyonLineCap::Square,
        }
    }

    const fn lyon_line_join(line_join: LineJoin) -> LyonLineJoin {
        match line_join {
            LineJoin::Miter => LyonLineJoin::Miter,
            LineJoin::MiterClip => LyonLineJoin::MiterClip,
            LineJoin::Round => LyonLineJoin::Round,
            LineJoin::Bevel => LyonLineJoin::Bevel,
        }
    }
}

/// Apply a blur-radius-based alpha attenuation to the shadow color
/// (placeholder until the rounded inset-mask shader lands), returning
/// the resulting linear RGBA. Returns `None` if the attenuated alpha
/// is fully transparent.
fn inset_shadow_attenuated_color(shadow: &crate::style::Shadow) -> Option<[f32; 4]> {
    let blur_attenuation = if shadow.blur_radius >= 1.0 {
        1.0 / (1.0 + shadow.blur_radius / 8.0)
    } else {
        1.0
    };
    let attenuated = Color {
        r: shadow.color.r,
        g: shadow.color.g,
        b: shadow.color.b,
        a: ((f32::from(shadow.color.a)) * blur_attenuation)
            .round()
            .clamp(0.0, 255.0) as u8,
    };
    if attenuated.is_transparent() {
        return None;
    }
    Some(color_to_linear(attenuated))
}

/// Compute the outer + inner SDF radii for an inset shadow.
///
/// Outer radii inherit from the source rect, clamped to half the
/// smallest dimension (CSS overlap rule). Inner radii shrink by the
/// thickness of the wider adjacent side — CSS's elliptical inner
/// corner reduced to a single circular radius (visually conservative
/// when sides are asymmetric, exact when equal).
fn inset_shadow_corner_radii(
    corner_radii: crate::layout::CornerRadii,
    scale_factor: f32,
    half_w: f32,
    half_h: f32,
    side_thicknesses: [f32; 4],
) -> ([f32; 4], [f32; 4]) {
    let max_r = half_w.min(half_h);
    let outer = [
        (corner_radii.top_left * scale_factor).clamp(0.0, max_r),
        (corner_radii.top_right * scale_factor).clamp(0.0, max_r),
        (corner_radii.bottom_right * scale_factor).clamp(0.0, max_r),
        (corner_radii.bottom_left * scale_factor).clamp(0.0, max_r),
    ];
    let [top, right, bottom, left] = side_thicknesses;
    let corner_thickness = [
        left.max(top),     // top-left
        right.max(top),    // top-right
        right.max(bottom), // bottom-right
        left.max(bottom),  // bottom-left
    ];
    let inner = [
        (outer[0] - corner_thickness[0]).max(0.0),
        (outer[1] - corner_thickness[1]).max(0.0),
        (outer[2] - corner_thickness[2]).max(0.0),
        (outer[3] - corner_thickness[3]).max(0.0),
    ];
    (outer, inner)
}

/// Emit the four corner vertices + six indices for an inset-shadow
/// quad. Each vertex carries the full inset-rect uniform set so the
/// SDF fragment shader can resolve coverage anywhere inside the
/// padded quad.
#[allow(clippy::too_many_arguments)]
fn emit_inset_shadow_quad(
    vertices: &mut Vec<RoundedRectVertex>,
    indices: &mut Vec<u32>,
    outer_rect: [f32; 4],
    outer_radii: [f32; 4],
    inner_rect: [f32; 4],
    inner_radii: [f32; 4],
    color: [f32; 4],
) {
    let [x0, y0, x1, y1] = outer_rect;
    let quad_left = x0 - SDF_ROUNDED_RECT_PADDING;
    let quad_top = y0 - SDF_ROUNDED_RECT_PADDING;
    let quad_right = x1 + SDF_ROUNDED_RECT_PADDING;
    let quad_bottom = y1 + SDF_ROUNDED_RECT_PADDING;
    let base = vertices.len() as u32;
    for position in [
        [quad_left, quad_top],
        [quad_right, quad_top],
        [quad_left, quad_bottom],
        [quad_right, quad_bottom],
    ] {
        vertices.push(RoundedRectVertex::inset(
            position,
            color,
            outer_rect,
            outer_radii,
            inner_rect,
            inner_radii,
        ));
    }
    indices.extend([base, base + 1, base + 2, base + 2, base + 1, base + 3]);
}
