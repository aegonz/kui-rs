//! Pipeline blend + depth-write variant selector (Phase B.5).
//!
//! Each shape pipeline (Unified, RoundedRect, LineAA, PathAA) lives in
//! three parallel variants whose only difference is the blend-state,
//! depth-write flag, and depth-compare function:
//!
//! - [`PipelineVariant::Translucent`] — `BlendState::ALPHA_BLENDING`
//!   (or `PREMULTIPLIED_ALPHA_BLENDING` for premultiplied-alpha
//!   pipelines), `depth_write_enabled = false`, `depth_compare =
//!   GreaterEqual`. Reads depth to be discarded by opaque-rejected
//!   fragments, but never writes depth itself so its translucent
//!   contribution doesn't occlude content behind it.
//! - [`PipelineVariant::Opaque`] — `BlendState::REPLACE` (i.e. `Src`,
//!   the source pixel replaces the destination unconditionally),
//!   `depth_write_enabled = true`, `depth_compare = GreaterEqual`.
//!   Writes to the depth buffer so later opaque fragments at the same
//!   `(x, y)` and same-or-lower depth get early-Z rejected before the
//!   fragment shader runs.
//! - [`PipelineVariant::DepthNoop`] — `BlendState::ALPHA_BLENDING`,
//!   `depth_write_enabled = false`, `depth_compare = Always`. Bypasses
//!   depth-testing entirely so the fragment paints regardless of the
//!   depth buffer's contents AND does not perturb it for subsequent
//!   draws. Used for boundary-slice replays (cached + snapshot paths)
//!   whose vertices carry the legacy `depth = 0.0` placeholder rather
//!   than the per-primitive depth slot assigned by `batch_sort`.
//!   Painter's algorithm preserves their visibility ordering through
//!   dispatch order (the BoundarySlice barrier in `batch_sort` is
//!   emitted at the correct position).
//!
//! wgpu bakes `blend_state`, `depth_write_enabled`, and `depth_compare`
//! into the pipeline at construction (none are dynamic state), so we
//! have to construct all three variants up-front. The translucent
//! variant is what today's render path dispatches for non-opaque
//! geometry; the opaque variant came online with B.5.4/B.7 wiring; the
//! depth-noop variant came online with Phase C.1.2.5 (boundary slice
//! depth-correctness fix).

/// Selector for the blend + depth-write + depth-compare configuration
/// baked into each pipeline at construction. Implementations of
/// `build()` in the `init::*_pipeline` modules call
/// [`Self::blend_state`] and pair it with the matching
/// `depth_state_for_variant` helper in the parent `unified` module.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum PipelineVariant {
    /// Premultiplied-alpha blending, no depth write, `GreaterEqual`
    /// depth compare.
    Translucent,
    /// `Src` (replace) blending, depth-write enabled, `GreaterEqual`
    /// depth compare.
    Opaque,
    /// Premultiplied-alpha blending, no depth write, `Always` depth
    /// compare. Boundary-slice replay variant — paints without
    /// interacting with the depth buffer either by read or write.
    DepthNoop,
}

impl PipelineVariant {
    /// Wgpu blend state to pair with this variant. Translucent /
    /// DepthNoop use `ALPHA_BLENDING` (premultiplied); opaque uses
    /// `REPLACE` so the fragment overwrites the destination
    /// unconditionally — necessary for the depth-buffer occlusion to
    /// produce identical output to a painter's-order draw.
    pub(crate) fn blend_state(self) -> wgpu::BlendState {
        match self {
            Self::Translucent | Self::DepthNoop => wgpu::BlendState::ALPHA_BLENDING,
            Self::Opaque => wgpu::BlendState::REPLACE,
        }
    }

    /// Pre-multiplied alpha blend variant, used by the static-graphic
    /// pipeline whose shader emits already-premultiplied colors.
    pub(crate) fn premultiplied_blend_state(self) -> wgpu::BlendState {
        match self {
            Self::Translucent | Self::DepthNoop => wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
            Self::Opaque => wgpu::BlendState::REPLACE,
        }
    }

    /// True when this variant writes to the depth buffer. Opaque
    /// fragments populate depth (so later occluded opaque fragments
    /// get early-Z rejected); translucent fragments only read;
    /// depth-noop fragments neither read nor write.
    pub(crate) fn depth_write_enabled(self) -> bool {
        match self {
            Self::Translucent | Self::DepthNoop => false,
            Self::Opaque => true,
        }
    }

    /// Depth comparison function to bake into the pipeline. Opaque /
    /// translucent variants test `GreaterEqual` (so higher per-primitive
    /// depths from `batch_sort` paint over lower ones); depth-noop
    /// uses `Always` to paint regardless of depth-buffer contents —
    /// needed for cached / snapshot boundary slices whose vertices
    /// were captured under the legacy depth-unaware path and carry
    /// `depth = 0.0` placeholders.
    pub(crate) fn depth_compare(self) -> wgpu::CompareFunction {
        match self {
            Self::Translucent | Self::Opaque => wgpu::CompareFunction::GreaterEqual,
            Self::DepthNoop => wgpu::CompareFunction::Always,
        }
    }
}
