//! Shape tessellation for the unified renderer.
//!
//! These methods convert shape primitives (rectangles, rounded rectangles,
//! circles, lines, paths) into triangle vertices/indices that share the
//! white-pixel UV from the unified atlas. Text tessellation lives in the
//! parent `unified` module because it has its own caching pipeline.

mod base;
mod paths_shadows;
mod shape_primitives;

pub(super) use base::SDF_ROUNDED_RECT_PADDING;

// The integration tests under `shapes/tests/` rely on `super::super::*`
// (via their `tests/support.rs` shim) to pick up the lyon types, the
// unified renderer, the AA helpers, and the rendering aliases that the
// original single-file `shapes.rs` had at module scope. Re-import them
// here under `cfg(test)` so the test module's wildcard import keeps
// working after the file split.
#[cfg(test)]
use base::{
    AA_SCRATCH, PATH_AA_INSIDE_D, PATH_AA_OUTER_D, VectorRasterizationPolicy, sample_paint_at_box,
};

#[cfg(test)]
use lyon_tessellation::{BuffersBuilder, FillOptions, FillTessellator, VertexBuffers};

#[cfg(test)]
use crate::style::Paint;

#[cfg(test)]
use super::super::tessellation::FEATHERING;
#[cfg(test)]
use super::super::types::{LineAAVertex, PathAAVertex, RoundedRectVertex, UnifiedVertex};
#[cfg(test)]
use super::UnifiedRenderer;

#[cfg(test)]
mod tests;
