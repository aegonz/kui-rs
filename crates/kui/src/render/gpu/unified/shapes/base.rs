//! Module-private utilities shared across shape-tessellation sub-modules.
//!
//! Holds: per-thread scratch pools (for the AA edge-feathering pass and the
//! path-AA tessellator), the boundary-edge bookkeeping struct, the
//! density-aware rasterization policy, the shader-side AA distance
//! constants, and the `Paint` sampling routine used by all gradient-aware
//! tessellation paths. Keeping these in one place avoids duplicating the
//! thread-local declarations across `shape_primitives` and `paths_shadows`.

use std::cell::RefCell;
use std::collections::HashMap;

use lyon_tessellation::{FillTessellator, StrokeTessellator, VertexBuffers};

use crate::style::Paint;

use super::super::super::tessellation::{FEATHERING, color_to_linear};
use super::super::super::types::UnifiedVertex;

// Per-thread scratch buffers for path AA edge feathering. Empty between
// calls because `Vec::append` and `drain(..)` move the contents out and
// preserve capacity.
thread_local! {
    pub(super) static AA_SCRATCH: RefCell<(Vec<UnifiedVertex>, Vec<u32>)> =
        const { RefCell::new((Vec::new(), Vec::new())) };
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MeshBoundaryEdge {
    pub(super) start: u32,
    pub(super) end: u32,
    pub(super) third: u32,
    pub(super) count: u32,
}

/// Per-thread allocation pool for `tessellate_path_aa`.
///
/// One instance lives in [`PATH_AA_SCRATCH`] per OS thread; each
/// invocation borrows it, clears the inner collections, fills them, and
/// returns — the underlying allocations persist across calls so the hot
/// path stays alloc-free. This mirrors [`AA_SCRATCH`] above. Under
/// `rayon` (Phase B) every worker thread automatically gets its own
/// pool with no extra plumbing.
pub(super) struct PathAaScratch {
    pub(super) fill_tessellator: FillTessellator,
    pub(super) stroke_tessellator: StrokeTessellator,
    pub(super) geometry: VertexBuffers<[f32; 2], u32>,
    pub(super) boundary_edges: HashMap<(u32, u32), MeshBoundaryEdge>,
}

impl Default for PathAaScratch {
    fn default() -> Self {
        Self {
            fill_tessellator: FillTessellator::new(),
            stroke_tessellator: StrokeTessellator::new(),
            geometry: VertexBuffers::new(),
            boundary_edges: HashMap::new(),
        }
    }
}

thread_local! {
    pub(super) static PATH_AA_SCRATCH: RefCell<PathAaScratch> =
        RefCell::new(PathAaScratch::default());
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct VectorRasterizationPolicy {
    pub(super) tolerance: f32,
    pub(super) edge_feathering: f32,
}

impl VectorRasterizationPolicy {
    pub(super) const HIGH_DENSITY_TOLERANCE: f32 = 0.05;
    const LOW_DENSITY_MAX_SCALE_FACTOR: f32 = 1.25;
    const LOW_DENSITY_TOLERANCE: f32 = 0.025;

    pub(super) fn for_scale_factor(scale_factor: f32) -> Self {
        let tolerance = if scale_factor.is_finite()
            && scale_factor > 0.0
            && scale_factor <= Self::LOW_DENSITY_MAX_SCALE_FACTOR
        {
            Self::LOW_DENSITY_TOLERANCE
        } else {
            Self::HIGH_DENSITY_TOLERANCE
        };

        Self {
            tolerance,
            edge_feathering: FEATHERING,
        }
    }
}

// Rounded-rect SDF coverage uses derivative-based AA in the shader. Keep the
// quad padding wider than the common one-pixel geometry feather so low-density
// displays do not clip the softened edge at diagonal corners. A raster
// snapshot of a boundary takes it into account
// (`boundary_raster_cache::GEOMETRY_REACH_PX`).
pub(in super::super) const SDF_ROUNDED_RECT_PADDING: f32 = FEATHERING * 2.0;

// PathAA: the mesh interior carries `signed_distance = -PATH_AA_PADDING` so
// `smoothstep(-fwidth(d), fwidth(d), d)` saturates to 1.0 inside the path.
// The boundary-edge skirt extends `PATH_AA_PADDING` physical pixels outward
// with `d = 0` at the inner endpoints (on the geometric boundary) and
// `d = +PATH_AA_PADDING` at the outer endpoints. The shader's smoothstep
// reads `fwidth(d)` so screen-space coverage stays correct under rotation
// and sub-pixel offsets, replacing the linear-alpha feather that the
// unified pipeline applied before Phase 3A.
pub(super) const PATH_AA_PADDING: f32 = FEATHERING;
pub(super) const PATH_AA_INSIDE_D: f32 = -PATH_AA_PADDING;
pub(super) const PATH_AA_BOUNDARY_D: f32 = 0.0;
pub(super) const PATH_AA_OUTER_D: f32 = PATH_AA_PADDING;

/// Sample a [`Paint`] at the given point in box-pixel coordinates and return
/// a linear-space RGBA value ready for the GPU.
///
/// CSS gradient axis convention:
/// - Linear: `angle = 0` points up (toward `y0`), increasing rotates
///   clockwise. `0` is the start of the gradient (offset 0), `1` the end
///   (offset 1).
/// - Radial: `t = distance / radius` along the elliptical axis defined by
///   `RadialSize`.
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_paint_at_box(
    paint: &Paint,
    px: f32,
    py: f32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    scale_factor: f32,
) -> [f32; 4] {
    let width = (x1 - x0).max(f32::EPSILON);
    let height = (y1 - y0).max(f32::EPSILON);

    let color = match paint {
        Paint::Solid(c) => *c,
        Paint::LinearGradient {
            angle_radians,
            stops,
        } => {
            // CSS angle convention: 0 = up. Direction vector (sin, -cos).
            let dx = angle_radians.sin();
            let dy = -angle_radians.cos();
            let cx = (x0 + x1) * 0.5;
            let cy = (y0 + y1) * 0.5;
            // Half-extent of the box along the gradient axis: project each
            // corner offset onto (dx, dy), take the max abs.
            let hw = width * 0.5;
            let hh = height * 0.5;
            let half_extent = (hw * dx).abs() + (hh * dy).abs();
            let projected = (px - cx) * dx + (py - cy) * dy;
            let t = if half_extent <= f32::EPSILON {
                0.5
            } else {
                projected / (2.0 * half_extent) + 0.5
            };
            crate::style::paint::sample_stops(stops, t)
        }
        Paint::RadialGradient {
            center,
            size,
            stops,
        } => {
            let cx = x0 + center.x * width;
            let cy = y0 + center.y * height;
            // The Paint is authored in logical pixels but we are sampling at
            // physical-pixel coordinates. Resolve the radii against the
            // logical-pixel box (so `ClosestSide`/`FarthestSide`/`FarthestCorner`
            // produce the right logical extents), then scale up to physical.
            let scale = scale_factor.max(f32::EPSILON);
            let resolved = size.resolve(width / scale, height / scale, *center);
            let rx = (resolved.rx * scale).max(f32::EPSILON);
            let ry = (resolved.ry * scale).max(f32::EPSILON);
            let nx = (px - cx) / rx;
            let ny = (py - cy) / ry;
            let t = (nx * nx + ny * ny).sqrt();
            crate::style::paint::sample_stops(stops, t)
        }
    };

    color_to_linear(color)
}
