//! Bounded backward-search batch coalescer.
//!
//! Pattern: Skia's `OpsTask::recordOp`
//! (`third_party/skia/src/gpu/ganesh/ops/OpsTask.cpp`). Walks
//! primitives in submission order; for each, searches backward
//! through the last `K = MAX_LOOKBACK` open batches looking for a
//! batch with matching (pipeline, texture) whose primitives don't
//! overlap anything submitted between then and now. Bounds-
//! disjointness is the reordering license.
//!
//! `MAX_LOOKBACK = 10` matches Skia's `kMaxOpMergeDistance`. Larger K
//! trades per-primitive search cost for better coalescing; profiling
//! showed Skia's empirical sweet spot.
//!
//! Phase B.3 of the GPU rendering efficiency plan. Wired into
//! `UnifiedRenderer` — called from `render_passes` as
//! `batch_primitives_with_depth_and_boundaries_flat`. Several simpler
//! variants (`batch_primitives`, `batch_primitives_with_boundaries`,
//! `batch_primitives_with_depth`, `batch_primitives_with_depth_and_boundaries`)
//! are used only from tests.

// Some public functions are only reachable from tests; suppress the
// crate-wide `-D warnings` dead-code lint to avoid spraying
// `#[allow(dead_code)]` on each item individually.
#![allow(dead_code)]

use smallvec::SmallVec;

use crate::layout::Rect;
use crate::render::primitives::Primitive;
use crate::render::recorded::BoundarySlice;

/// Maximum number of recent batches the coalescer searches when
/// trying to merge a new primitive. Matches Skia's
/// `kMaxOpMergeDistance`.
const MAX_LOOKBACK: usize = 10;

/// Per-primitive depth increment used by [`batch_primitives_with_depth`].
///
/// Matches Flutter Impeller's `kDepthEpsilon`
/// (`flutter/impeller/entity/entity.cc:94`). The value is `1 / 262_144.0`,
/// chosen so 262,143 primitives fit in the `[0, 1)` range a depth
/// buffer represents.
pub const DEPTH_EPSILON: f32 = 1.0 / 262_144.0;

/// Render-pipeline classes a primitive can land in. Two primitives
/// can only join the same draw batch if they target the same pipeline
/// tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PipelineTier {
    /// Solid axis-aligned `Rect` (no rounding), sharp-corner outset
    /// `Shadow`, `Circle` (feathered fan/ring polygons), and `Text`
    /// glyph quads — everything `tessellate_*` writes into the
    /// unified vertex stream.
    Unified,
    /// Rounded `Rect`, inset / rounded-corner `Shadow` — SDF coverage
    /// at the rounded edge.
    RoundedRect,
    /// `Line` (anti-aliased stroke quads).
    LineAA,
    /// `Path`.
    PathAA,
    /// `Image`, `StaticGraphic` (texture-sampled).
    Image,
    /// `BackdropBlur` — singleton, hard barrier (cannot coalesce or
    /// be reordered).
    Backdrop,
    /// User `Shader` — singleton, hard barrier (cannot coalesce or
    /// be reordered).
    Shader,
}

/// Stable identifier for a texture binding. `None` means the pipeline
/// doesn't sample from a texture (solid geometry). `Some(id)` is a
/// stable per-document id (image / static-graphic) or a sentinel for
/// the shared glyph atlas. The actual atlas / texture types live in
/// `atlas.rs` and `unified_atlas.rs`; this batcher works in terms of
/// opaque ids so it can stay independent of the renderer's GPU state.
pub type TextureHandle = u64;

/// Sentinel `TextureHandle` for the glyph atlas. All `Text`
/// primitives share this id because the renderer uses a single
/// unified glyph atlas. Set to `u64::MAX` so it never collides with
/// an [`ImageDocument`] / [`GraphicDocument`] id (those come from a
/// process-wide counter starting at 0).
pub const GLYPH_ATLAS_HANDLE: TextureHandle = u64::MAX;

/// Compound key identifying a draw call. Two primitives with the
/// same `BatchKey` can share a draw call (subject to bounds /
/// barrier constraints).
///
/// `is_opaque` separates the opaque-blend (Src + depth-write) and
/// translucent-blend (SrcOver + no depth-write) pipeline variants
/// introduced in Phase B.5.3. Two primitives that share pipeline + texture
/// but differ in opacity cannot merge — they dispatch through different
/// pipeline objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BatchKey {
    pub pipeline: PipelineTier,
    pub texture: Option<TextureHandle>,
    /// Set when every primitive in this batch is
    /// [`Primitive::is_opaque`] — the batch can dispatch through the
    /// pipeline's opaque variant (B.5.3) and the resolver may reverse
    /// it within a clip layer (B.5.4). Mixed-opacity primitives
    /// cannot share a batch.
    pub is_opaque: bool,
}

/// Index into the caller's `&[Primitive]` slice. Preserved through
/// `Group` recursion so the consumer can rebuild draw order against
/// the flattened primitive stream.
pub type PrimitiveIdx = usize;

/// What kind of batch this is — `Normal` batches coalesce;
/// `Singleton`, the `ClipOpen`/`ClipClose` markers, the
/// `BoundarySlice` marker, and the `EffectGroup` marker are hard
/// barriers that nothing else can merge into or skip past.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchKind {
    /// Coalescable primitives — N primitives → 1 draw call.
    Normal,
    /// `BackdropBlur`, `Shader` — never coalesce.
    Singleton,
    /// Opens a clip scope. Sub-batches follow until matching
    /// `ClipClose`.
    ClipOpen {
        /// Clip shape in world space (currently always a rect).
        clip: ClipShape,
        /// 1-based nesting depth (outermost clip is depth 1).
        depth: usize,
    },
    /// Closes a clip scope.
    ClipClose { depth: usize },
    /// Pre-tessellated boundary slice barrier. Carries an index into
    /// the caller-provided `boundary_slices` slice; the dispatcher
    /// uses that to resolve cache-hit / snapshot-miss handling for
    /// the corresponding [`crate::render::recorded::BoundarySlice`].
    /// Hard barrier: backward-search stops here; consecutive-coalesce
    /// flushes before emitting. Equivalent to `Singleton` in barrier
    /// semantics.
    BoundarySlice {
        /// Index into the `boundary_slices` slice passed to
        /// [`batch_primitives_with_boundaries`].
        boundary_idx: usize,
    },
    /// Group primitive carrying a [`crate::render::GroupEffect`]
    /// (Blur, Composite, Shader, Mask, etc.). The renderer dispatches
    /// the whole subtree through the legacy scratch-pass +
    /// composite-quad helpers shared with the original tessellator
    /// (`tess_dispatch::tessellate_group_primitive`); the children
    /// never participate in the outer batch_sort and consume no flat
    /// indices.
    ///
    /// Hard barrier: backward-search stops here; consecutive-coalesce
    /// flushes before emitting. Equivalent to `Singleton` in barrier
    /// semantics — one outer flat-index slot is consumed for the
    /// group itself so the depth-assignment pass keeps painter's-order
    /// monotonicity against surrounding leaves.
    EffectGroup {
        /// Flat index of the group primitive in the slice passed to
        /// [`batch_primitives_with_boundaries`] /
        /// [`batch_primitives_with_depth_and_boundaries`]. The
        /// dispatcher resolves it back to the [`Primitive::Group`]
        /// reference against the *same* slice the coalescer ran on —
        /// not against the original `&[Primitive]` the caller handed
        /// to the renderer. In `render_source_v2` today that slice is
        /// `pruned` (the post-occlusion-cull compacted copy); both
        /// the coalescer and the dispatcher index into it, so the
        /// contract holds. Any future caller pre-processing the
        /// primitive stream (other than the existing pass-through
        /// boundary-slice handling) must keep this invariant or the
        /// resolved primitive will be wrong.
        prim_idx: PrimitiveIdx,
    },
}

/// Shape of a clip scope. Currently `GroupPrimitive::clip` is always
/// a `Rect`, so this enum has a single variant. Kept as an enum so
/// rounded-rect and path clips can land without an API break.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClipShape {
    Rect(Rect),
}

impl Eq for ClipShape {}

/// One unit of GPU work. A `Normal` batch holds the primitive indices
/// that share a draw call plus the union of their bounds (used to
/// arbitrate further merges). Marker batches (`Singleton`,
/// `ClipOpen`/`ClipClose`) carry an empty `primitives` vec.
#[derive(Debug, Clone)]
pub struct DrawBatch {
    pub key: BatchKey,
    /// Indices into the original (flattened) primitive stream. For
    /// marker batches this is empty.
    pub primitives: SmallVec<[PrimitiveIdx; 32]>,
    /// Monotonically-increasing depth value for each primitive in
    /// [`Self::primitives`]. `depths[i]` is the depth of `primitives[i]`.
    /// Populated by [`batch_primitives_with_depth`]; left empty by
    /// [`batch_primitives`]. The vertex shader reads this and writes
    /// `position.z` so the depth buffer's `GreaterEqual` test can early-
    /// reject occluded opaque fragments (Phase B.5.3 / B.5.4).
    pub depths: SmallVec<[f32; 32]>,
    /// Union of bounds of all primitives in this batch (for marker
    /// batches, the source primitive's own bounds). A batch holding
    /// any unbounded primitive (`bounds() == None`, i.e. text) carries
    /// [`EVERYTHING_BOUNDS`] so the backward-search skip license never
    /// applies across it (audit E4).
    pub union_bounds: Rect,
    pub kind: BatchKind,
}

/// Classify a primitive into its pipeline tier. Two primitives can
/// only share a draw call if they classify to the same tier.
///
/// Mirrors the dispatch in `tess_dispatch::tessellate_one_primitive`
/// (`Primitive::Rect` with non-zero corner radii flows through the
/// rounded-rect pipeline; `Primitive::Line` and `Primitive::Text`
/// share the LineAA pipeline; texture-sampled primitives all share
/// the Image pipeline). Hard-barrier variants — `BackdropBlur` and
/// `Shader` — get dedicated tiers so the coalescer can reject them
/// up-front via [`barrier_kind`].
///
/// `Primitive::Group` is unreachable here because group recursion is
/// dispatched separately in [`batch_primitives_inner`]; the inner
/// loop classifies children, never the group itself.
pub fn pipeline_for(prim: &Primitive) -> PipelineTier {
    match prim {
        Primitive::Rect(r) if !r.corner_radii.is_zero() => PipelineTier::RoundedRect,
        Primitive::Rect(_) => PipelineTier::Unified,
        // `tessellate_circle` emits feathered fan/ring polygons of
        // `UnifiedVertex` into the unified scratch stream — it does NOT
        // route through the rounded-rect SDF. Audit E1: classifying
        // Circle as `RoundedRect` made the v2 dispatcher bind the
        // rounded-rect pipeline + vertex buffer while the indices
        // addressed the unified stream, so circles drew blank/garbage
        // (same failure mode as the Text-vs-LineAA bug below). The
        // classifier must mirror the tessellator's actual destination;
        // the classifier/tessellator cross-check test in
        // `unified/tests.rs` pins every variant.
        Primitive::Circle(_) => PipelineTier::Unified,
        Primitive::Line(_) => PipelineTier::LineAA,
        // Text glyph quads ARE atlas-textured rects, not anti-aliased
        // strokes — `tessellate_text` writes UnifiedVertex records into
        // the unified vertex buffer (with glyph atlas UVs) and the
        // unified pipeline samples them via the GLYPH_ATLAS_HANDLE
        // texture bind group. Classifying Text as `LineAA` (as Phase B
        // did) put the v2 dispatcher on the LineAA pipeline + LineAA
        // vertex buffer, neither of which contains the text data:
        // result was every text primitive rendering blank. The legacy
        // path's `tessellate_primitive_and_push_batch` picks the
        // pipeline based on which scratch buffer received vertices, so
        // it always got this right; v2 picks it from `pipeline_for` up
        // front, so the classifier here has to match the buffer the
        // tessellator actually writes into.
        Primitive::Text(_) => PipelineTier::Unified,
        Primitive::Path(_) => PipelineTier::PathAA,
        // Shadow's actual pipeline depends on its data: the inset
        // shadow path always renders via the rounded-rect SDF, and the
        // outset path picks rounded-rect-vs-unified based on whether
        // any *effective* corner radius is non-zero — `tessellate_shadow`
        // inflates the source corner radii by a positive
        // `spread_radius`, so a sharp-corner outset shadow with spread
        // still routes through the rounded-rect SDF (caught by the
        // audit-E1 classifier/tessellator cross-check). Classifier must
        // mirror what `tessellate_shadow` actually writes; otherwise
        // the v2 dispatcher binds the wrong pipeline + vertex buffer
        // and the shadow renders blank (same failure mode as the
        // Text-vs-LineAA bug). The legacy
        // `tessellate_primitive_and_push_batch` buffer-inspection
        // picked this correctly per-call; the v2 classifier has to
        // encode the data dependency directly.
        Primitive::Shadow(s) => {
            if s.shadow.inset || !s.corner_radii.is_zero() || s.shadow.spread_radius > 0.0 {
                PipelineTier::RoundedRect
            } else {
                PipelineTier::Unified
            }
        }
        Primitive::Image(_) | Primitive::StaticGraphic(_) => PipelineTier::Image,
        Primitive::BackdropBlur(_) => PipelineTier::Backdrop,
        Primitive::Shader(_) => PipelineTier::Shader,
        Primitive::Group(_) => {
            // Groups are recursed in `batch_primitives_inner`, never
            // classified directly. Reaching here is a bug.
            unreachable!("groups are recursed, not classified")
        }
    }
}

/// Classify a primitive's texture binding. `None` means the pipeline
/// renders without a texture sample (solid shapes). The returned
/// handle is opaque — see [`TextureHandle`].
pub fn texture_for(prim: &Primitive) -> Option<TextureHandle> {
    match prim {
        Primitive::Text(_) => Some(GLYPH_ATLAS_HANDLE),
        Primitive::Image(i) => Some(i.document.id()),
        Primitive::StaticGraphic(g) => Some(g.document.id()),
        _ => None,
    }
}

/// Coalesce `prims` into draw batches using Skia's bounded
/// backward-search pattern (`OpsTask::recordOp`, K=10).
///
/// Pure function — no side effects. Returns batches in render order.
/// Algorithm:
///
/// 1. Walk primitives in submission order. `Group` is recursed; a
///    single-child unclipped group is bypassed (Chromium's
///    `CanPassBeDrawnDirectly`).
/// 2. Each leaf / singleton primitive gets a stable flat index from
///    a depth-first traversal counter. Markers (`ClipOpen`,
///    `ClipClose`) carry empty `primitives`.
/// 3. For each leaf, search the last [`MAX_LOOKBACK`] batches for a
///    merge candidate. License to skip past intervening non-matching
///    batches: bounds-disjointness with their `union_bounds`. If the
///    new primitive's bounds overlap any intervening batch the search
///    stops (reordering past an overlap would change the painter's
///    order result). Hard barriers (`Singleton`, `ClipOpen`,
///    `ClipClose`) unconditionally stop the search.
///
/// Equivalent to calling [`batch_primitives_with_boundaries`] with an
/// empty `boundary_slices` slice. Callers that have boundary slices
/// should prefer the explicit form.
pub fn batch_primitives(prims: &[Primitive]) -> Vec<DrawBatch> {
    let mut batches: Vec<DrawBatch> = Vec::with_capacity(prims.len() / 4 + 1);
    let mut next_idx: PrimitiveIdx = 0;
    let mut flat_prims: Vec<&Primitive> = Vec::new();
    batch_primitives_inner(prims, 0, &[], &mut batches, &mut next_idx, &mut flat_prims);
    batches
}

/// [`batch_primitives`] + boundary-slice barrier markers.
///
/// Boundary slices arrive as pre-tessellated geometry from a previous
/// frame's snapshot (cache hit) or are tessellated and snapshotted live
/// (cache miss). Either way they're a hard barrier in batch_sort —
/// equivalent to `Singleton` — so a [`BatchKind::BoundarySlice`]
/// marker is emitted at `slice.start`, the slice's primitives at
/// `[slice.start, slice.end)` are NOT individually batched (the cache
/// covers them), and the post-slice search restarts past the barrier.
///
/// `boundary_slices` carries top-level boundary annotations only —
/// recursive calls into `Group` children pass an empty slice. The
/// emitted `BoundarySlice` marker's `boundary_idx` is the slice's
/// position in the input `boundary_slices` array, so the dispatcher
/// can resolve back to the [`BoundarySlice`] struct (boundary id,
/// cache_hit flag, etc.) at draw time.
pub fn batch_primitives_with_boundaries(
    prims: &[Primitive],
    boundary_slices: &[BoundarySlice],
) -> Vec<DrawBatch> {
    let mut batches: Vec<DrawBatch> = Vec::with_capacity(prims.len() / 4 + 1);
    let mut next_idx: PrimitiveIdx = 0;
    let mut flat_prims: Vec<&Primitive> = Vec::new();
    batch_primitives_inner(
        prims,
        0,
        boundary_slices,
        &mut batches,
        &mut next_idx,
        &mut flat_prims,
    );
    batches
}

/// [`batch_primitives`] + per-primitive depth assignment.
///
/// Walks the resulting batches and assigns a monotonically-increasing
/// depth value to each primitive, indexed by **submission order** (not
/// batch order). A primitive submitted earlier always gets a smaller
/// depth value than one submitted later, regardless of which batch each
/// ends up in.
///
/// Each successive primitive's depth is `DEPTH_EPSILON` larger than the
/// previous one, so up to `262_144` primitives fit in the `[0, 1)`
/// range a depth buffer represents (matches Impeller's `kDepthEpsilon`).
///
/// Marker batches (`ClipOpen`/`ClipClose`) carry empty `primitives` and
/// therefore an empty `depths` array.
///
/// Equivalent to calling [`batch_primitives_with_depth_and_boundaries`]
/// with an empty `boundary_slices` slice. Callers that have boundary
/// slices should prefer the explicit form.
pub fn batch_primitives_with_depth(prims: &[Primitive]) -> Vec<DrawBatch> {
    batch_primitives_with_depth_and_boundaries(prims, &[])
}

/// [`batch_primitives_with_depth`] + boundary-slice barrier markers.
///
/// Same depth-assignment scheme as [`batch_primitives_with_depth`]:
/// every primitive in the input gets a depth proportional to its
/// submission index, regardless of which batch the coalescer placed
/// it in. Boundary-slice markers carry no `depths` payload (they
/// dispatch their own pre-tessellated geometry which already carries
/// depth, or have a fixed depth assignment at dispatch time —
/// see Phase C.2).
pub fn batch_primitives_with_depth_and_boundaries(
    prims: &[Primitive],
    boundary_slices: &[BoundarySlice],
) -> Vec<DrawBatch> {
    let (batches, _flat) = batch_primitives_with_depth_and_boundaries_flat(prims, boundary_slices);
    batches
}

/// [`batch_primitives_with_depth_and_boundaries`] + the parallel
/// flat-primitive list the dispatcher resolves indices against.
///
/// Phase C.1.3.5: returns a `Vec<&Primitive>` whose length equals the
/// final `next_idx` value. `flat_prims[i]` is the primitive that
/// `batch_sort` referred to as index `i` — including primitives nested
/// inside non-effect Groups, which the outer `prims` slice doesn't
/// expose. The dispatcher MUST resolve indices against this slice
/// rather than the outer one; otherwise `prims[i]` panics on any
/// stream containing a non-effect Group with multiple children (chart
/// scenes hit this routinely).
///
/// Audit E6: the entries are *references* into `prims` (group children
/// borrow through their parent, which lives in `prims`), so building
/// the flat list never deep-clones a primitive. The previous owned
/// `Vec<Primitive>` cloned every leaf — recursive child Vecs, text
/// Strings, path command lists — once per frame.
pub fn batch_primitives_with_depth_and_boundaries_flat<'a>(
    prims: &'a [Primitive],
    boundary_slices: &[BoundarySlice],
) -> (Vec<DrawBatch>, Vec<&'a Primitive>) {
    let mut batches: Vec<DrawBatch> = Vec::with_capacity(prims.len() / 4 + 1);
    let mut next_idx: PrimitiveIdx = 0;
    let mut flat_prims: Vec<&Primitive> = Vec::with_capacity(prims.len());
    batch_primitives_inner(
        prims,
        0,
        boundary_slices,
        &mut batches,
        &mut next_idx,
        &mut flat_prims,
    );

    // Pre-size the depths array of each batch. Marker batches stay at
    // zero length because their `primitives` vec is empty.
    for batch in &mut batches {
        batch.depths = std::iter::repeat_n(0.0, batch.primitives.len()).collect();
    }

    // Build (primitive_idx, batch_idx, position_within_batch) tuples so
    // we can write each primitive's depth directly into the
    // corresponding `depths[pos]` slot. The backward-search coalescer
    // can move a primitive into an earlier batch, so primitive indices
    // are not necessarily contiguous within a batch.
    let total: usize = batches.iter().map(|b| b.primitives.len()).sum();
    let mut prim_to_location: Vec<(PrimitiveIdx, usize, usize)> = Vec::with_capacity(total);
    for (batch_idx, batch) in batches.iter().enumerate() {
        for (pos, &p_idx) in batch.primitives.iter().enumerate() {
            prim_to_location.push((p_idx, batch_idx, pos));
        }
    }
    prim_to_location.sort_by_key(|t| t.0);

    // Audit E8(a): the ramp must stay strictly below 1.0 — the
    // 262,145th primitive would otherwise land at z = 1.0+, get
    // clipped by the rasterizer, and silently vanish. Saturate at
    // `1.0 - DEPTH_EPSILON` instead: primitives past the cap share
    // the final depth slot (degraded opaque-reordering fidelity,
    // never a dropped primitive). Below the cap the math is exact
    // (every `k * 2⁻¹⁸`, `k ≤ 2¹⁸`, is exactly representable, so the
    // running `+=` never drifts).
    const DEPTH_MAX: f32 = 1.0 - DEPTH_EPSILON;
    let mut depth: f32 = 0.0;
    let mut saturated = false;
    for (_p_idx, batch_idx, pos) in prim_to_location {
        // Warn when a primitive is actually ASSIGNED a shared
        // (clamped) depth — the first degraded primitive is #262,145.
        // Primitive #262,144 sets `saturated` (its successor would
        // overflow) but itself still gets the exact, unshared
        // `DEPTH_MAX` slot; a frame of exactly 262,144 primitives is
        // not degraded and must not warn.
        if saturated {
            depth_saturation_warn_once(total);
        }
        batches[batch_idx].depths[pos] = depth;
        let next = depth + DEPTH_EPSILON;
        if next > DEPTH_MAX {
            saturated = true;
        }
        depth = next.min(DEPTH_MAX);
    }

    (batches, flat_prims)
}

/// Warn (once per process) when a frame exceeds the
/// `1 / DEPTH_EPSILON = 262,144` per-frame depth-slot capacity. Past
/// the cap, primitives share the final depth slot — they still draw in
/// painter's order within translucent batches, but opaque
/// depth-reordering fidelity degrades. A scene this large should be
/// chunked behind repaint boundaries anyway.
fn depth_saturation_warn_once(total_primitives: usize) {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        tracing::warn!(
            total_primitives,
            "kui depth-slot capacity (262,144 primitives) exceeded; depth ramp \
             clamped at 1.0 - DEPTH_EPSILON for the remainder of the frame"
        );
    });
}

/// Recursive helper for [`batch_primitives`].
///
/// `clip_depth` tracks the current clip nesting level — used only as
/// the metadata field of emitted `ClipOpen` / `ClipClose` markers.
/// The hard-barrier check on those markers is unconditional, so the
/// depth doesn't gate the search itself.
///
/// `next_idx` is a depth-first flat counter that increments once per
/// emitted leaf or singleton primitive. Group structural primitives
/// don't consume an index slot; their children get sequential indices
/// inside the recursive call.
///
/// `flat_prims` (Phase C.1.3.5) is the parallel-grown list of primitives
/// the dispatcher resolves indices against. Every increment of
/// `next_idx` pushes the corresponding primitive into `flat_prims`, so
/// `flat_prims[idx]` is always the primitive the index refers to —
/// including primitives nested inside non-effect Groups, whose
/// `next_idx` values exceed the outer slice's length. Without this
/// parallel slice, the dispatcher's `prims[i]` would panic on any
/// stream containing a non-effect Group with multiple children (chart
/// scenes hit this routinely). Entries are borrowed, never cloned
/// (audit E6) — group children borrow through their parent primitive,
/// so one lifetime covers the whole flattened tree.
#[allow(
    clippy::too_many_lines,
    reason = "single recursive function enumerating every Primitive variant's \
              batching contract — splitting would obscure the per-variant logic"
)]
fn batch_primitives_inner<'a>(
    prims: &'a [Primitive],
    clip_depth: usize,
    boundary_slices: &[BoundarySlice],
    batches: &mut Vec<DrawBatch>,
    next_idx: &mut PrimitiveIdx,
    flat_prims: &mut Vec<&'a Primitive>,
) {
    // Build a `start -> boundary_idx` lookup. Only valid slices land in
    // the map (`start < end <= prims.len()`); slices invalidated by a
    // post-recording drain — e.g. an enclosing `with_blur` /
    // `with_compositing_group` that turned the boundary into an
    // unconditional re-tessellation site — are silently dropped here so
    // they cannot redirect dispatch onto wrong indices. The lookup is
    // only consulted at the top of this scope (group recursion passes
    // an empty `boundary_slices` slice).
    //
    // SmallVec keeps this branch zero-alloc on the common no-boundary
    // path. Linear scan beats a HashMap for the typical handful of
    // slices a frame carries.
    let mut slice_starts: SmallVec<[(usize, usize); 8]> = SmallVec::new();
    for (idx, slice) in boundary_slices.iter().enumerate() {
        if slice.start < slice.end && slice.end <= prims.len() {
            slice_starts.push((slice.start, idx));
        }
    }

    let mut i = 0;
    while i < prims.len() {
        // Check if a boundary slice starts at this index. If so, emit
        // a hard-barrier marker carrying the slice's index into the
        // caller-provided `boundary_slices` slice, advance past the
        // slice's range without classifying its primitives, and skip
        // to the post-slice resume point.
        if let Some(&(_, slice_idx)) = slice_starts.iter().find(|(start, _)| *start == i) {
            let slice = &boundary_slices[slice_idx];
            // Union the slice's primitives' bounds for the marker's
            // `union_bounds`. Used only by future optimization passes
            // (e.g. damage scissor refinement); the hard-barrier check
            // itself is unconditional.
            let mut slice_bounds: Option<Rect> = None;
            for prim in &prims[slice.start..slice.end] {
                if let Some(bounds) = prim.bounds() {
                    slice_bounds = Some(match slice_bounds {
                        Some(existing) => existing.union(&bounds),
                        None => bounds,
                    });
                }
            }
            batches.push(DrawBatch {
                key: BatchKey {
                    // Boundary slice markers carry no primitives and
                    // dispatch through their own bespoke path
                    // (`try_handle_boundary_slice`), so the
                    // pipeline/texture/is_opaque fields are unused.
                    // Set defensively to safe defaults.
                    pipeline: PipelineTier::Unified,
                    texture: None,
                    is_opaque: false,
                },
                primitives: SmallVec::new(),
                depths: SmallVec::new(),
                union_bounds: slice_bounds.unwrap_or(Rect::ZERO),
                kind: BatchKind::BoundarySlice {
                    boundary_idx: slice_idx,
                },
            });
            i = slice.end;
            continue;
        }

        let prim = &prims[i];
        match prim {
            // Chromium's `CanPassBeDrawnDirectly` — a Group with no
            // clip, no effect, and exactly one child contributes
            // nothing paint-wise. Recurse directly into the child
            // without emitting a clip scope or producing any marker
            // batch. The child still goes through the normal
            // `place_primitive` path, so it participates in
            // backward-search merging with peers around the group.
            //
            // Excludes groups carrying an effect — the effect
            // (Blur, Composite, etc.) IS paint-meaningful and must
            // dispatch through its scratch-pass helper.
            Primitive::Group(g)
                if g.clip.is_none() && g.effect.is_none() && g.primitives.len() == 1 =>
            {
                batch_primitives_inner(
                    &g.primitives,
                    clip_depth,
                    &[],
                    batches,
                    next_idx,
                    flat_prims,
                );
            }
            // Group with an effect (Blur, Composite, Shader, Mask,
            // etc.): hard barrier — emit an `EffectGroup` marker and
            // do NOT recurse into children. The dispatcher's
            // scratch-pass helpers (shared with the legacy
            // tessellator) handle the whole subtree as an atomic
            // unit: render children to a scratch texture, push ONE
            // composite quad into the main pass. Children never
            // participate in the outer batch_sort and consume no flat
            // indices.
            //
            // The marker consumes one outer flat-index slot for the
            // group itself so depth assignment keeps painter's-order
            // monotonicity against surrounding leaves. The composite
            // quad inherits this slot's depth at dispatch time.
            Primitive::Group(g) if g.effect.is_some() => {
                let idx = *next_idx;
                *next_idx += 1;
                flat_prims.push(prim);
                let group_bounds = g.cached_aabb().unwrap_or(Rect::ZERO);
                batches.push(DrawBatch {
                    key: BatchKey {
                        // Effect-group markers carry no primitives at the
                        // outer geometry level — the dispatcher walks
                        // its own bespoke path through
                        // `tessellate_group_primitive`. The
                        // pipeline/texture/is_opaque fields are unused;
                        // set defensively to safe defaults.
                        pipeline: PipelineTier::Unified,
                        texture: None,
                        is_opaque: false,
                    },
                    primitives: SmallVec::from_slice(&[idx]),
                    depths: SmallVec::new(),
                    union_bounds: group_bounds,
                    kind: BatchKind::EffectGroup { prim_idx: idx },
                });
            }
            // Clipped group: emit a ClipOpen marker, recurse children
            // at clip_depth + 1, emit a ClipClose marker. The markers
            // are hard barriers — the backward search treats them
            // like Singletons, so children can't merge with outer
            // peers and outer peers can't merge across the scope.
            Primitive::Group(g) => {
                if let Some(clip_rect) = g.clip {
                    let scope_depth = clip_depth + 1;
                    let group_bounds = g.cached_aabb().unwrap_or(Rect::ZERO);
                    batches.push(DrawBatch {
                        key: BatchKey {
                            pipeline: PipelineTier::Unified,
                            texture: None,
                            // Clip markers carry no primitives and never
                            // dispatch through a pipeline — `is_opaque`
                            // is unused, set to `false` defensively.
                            is_opaque: false,
                        },
                        primitives: SmallVec::new(),
                        depths: SmallVec::new(),
                        union_bounds: group_bounds,
                        kind: BatchKind::ClipOpen {
                            clip: ClipShape::Rect(clip_rect),
                            depth: scope_depth,
                        },
                    });
                    batch_primitives_inner(
                        &g.primitives,
                        scope_depth,
                        &[],
                        batches,
                        next_idx,
                        flat_prims,
                    );
                    batches.push(DrawBatch {
                        key: BatchKey {
                            pipeline: PipelineTier::Unified,
                            texture: None,
                            is_opaque: false,
                        },
                        primitives: SmallVec::new(),
                        depths: SmallVec::new(),
                        union_bounds: group_bounds,
                        kind: BatchKind::ClipClose { depth: scope_depth },
                    });
                } else {
                    // Unclipped multi-child group: flatten children
                    // into the outer stream.
                    batch_primitives_inner(
                        &g.primitives,
                        clip_depth,
                        &[],
                        batches,
                        next_idx,
                        flat_prims,
                    );
                }
            }
            // Hard-barrier primitives — emit as a Singleton batch.
            // They get a flat index because consumers will need to
            // address them when materialising side data
            // (BackdropBlurJob, ShaderPaintJob).
            _ if barrier_kind_for(prim).is_some() => {
                let idx = *next_idx;
                *next_idx += 1;
                flat_prims.push(prim);
                let bounds = prim.bounds().unwrap_or(Rect::ZERO);
                batches.push(DrawBatch {
                    key: BatchKey {
                        pipeline: pipeline_for(prim),
                        texture: texture_for(prim),
                        // Singletons (BackdropBlur, Shader) are never
                        // classified opaque — `is_opaque` always
                        // false. They're hard barriers anyway, so the
                        // resolver never partitions them.
                        is_opaque: prim.is_opaque(),
                    },
                    primitives: SmallVec::from_slice(&[idx]),
                    depths: SmallVec::new(),
                    union_bounds: bounds,
                    kind: barrier_kind_for(prim).expect("barrier predicate just succeeded"),
                });
            }
            // Plain leaf: take the next flat index and run the
            // bounded backward-search placement.
            _ => {
                let idx = *next_idx;
                *next_idx += 1;
                flat_prims.push(prim);
                place_primitive(prim, idx, batches);
            }
        }
        i += 1;
    }
}

/// Conservative bounds for primitives whose true extent is unknown to
/// the batcher (`Primitive::bounds() == None`, i.e. `Text` — measuring
/// needs the text system). Overlaps every finite rect under the strict
/// [`Rect::intersects`], so the skip license never applies to or
/// across a batch containing an unbounded primitive.
///
/// Since audit J13, [`Rect::INFINITE`] carries the same
/// large-but-finite representation this constant pioneered (E4), so
/// the two are now literally the same rect; the local name stays for
/// the batcher-specific rationale above.
const EVERYTHING_BOUNDS: Rect = Rect::INFINITE;

/// Place a single non-group, non-barrier primitive into the running
/// `batches` vec via Skia's bounded backward search.
///
/// Called from [`batch_primitives_inner`] for each leaf primitive,
/// after group recursion and boundary-slice barrier emission have
/// dispatched their special cases. The shared call site lets group
/// children and top-level leaves traverse the same coalesce logic.
fn place_primitive(prim: &Primitive, idx: PrimitiveIdx, batches: &mut Vec<DrawBatch>) {
    let key = BatchKey {
        pipeline: pipeline_for(prim),
        texture: texture_for(prim),
        // Phase B.5.4: opaque and translucent primitives dispatch
        // through different pipeline variants (Src vs SrcOver blend,
        // depth-write on vs off) — they cannot share a batch even if
        // pipeline + texture match.
        is_opaque: prim.is_opaque(),
    };
    // Audit E4: `bounds() == None` means "potentially everywhere" —
    // the same convention `occlusion.rs` uses. The previous
    // `unwrap_or(Rect::ZERO)` inverted it: a zero rect overlaps
    // NOTHING under the strict `Rect::intersects`, so text skipped
    // past overlapping translucent batches (drawing under highlights
    // it was submitted above) and later batches skipped past text.
    // Depth can't repair the reorder — translucent batches don't
    // write depth, so blend order IS batch order.
    let Some(bounds) = prim.bounds() else {
        place_unbounded_primitive(key, idx, batches);
        return;
    };

    // Skia's bounded backward search:
    //   Walk back through the last MAX_LOOKBACK batches. For each:
    //     - If the batch is a hard barrier
    //       (Singleton / ClipOpen / ClipClose), STOP — never reorder
    //       past a barrier.
    //     - If the batch's key matches AND every intervening batch's
    //       union bounds is disjoint from `bounds`, MERGE into it.
    //     - Otherwise, can we keep skipping past this batch? Yes iff
    //       our bounds are disjoint from this batch's union bounds.
    //       If they overlap, STOP — reordering past an overlap would
    //       change painter's-order semantics.
    let lookback_start = batches.len().saturating_sub(MAX_LOOKBACK);
    for batch_idx in (lookback_start..batches.len()).rev() {
        let candidate = &batches[batch_idx];

        // Hard barriers stop the search regardless of bounds.
        match candidate.kind {
            BatchKind::Singleton
            | BatchKind::ClipOpen { .. }
            | BatchKind::ClipClose { .. }
            | BatchKind::BoundarySlice { .. }
            | BatchKind::EffectGroup { .. } => {
                break;
            }
            BatchKind::Normal => {}
        }

        if candidate.key == key {
            // Found a key-compatible candidate. Verify that
            // every batch we'd be reordering across (the ones
            // BETWEEN candidate and the tail) is bounds-disjoint
            // from `bounds`. The backward-walk invariant is that
            // every intervening batch we've already skipped is
            // disjoint (otherwise we'd have broken out earlier);
            // re-check defensively so the check is local to this
            // call site and any future loop-shape changes can't
            // silently violate it.
            let mut clear_path = true;
            for intervening in batches.iter().skip(batch_idx + 1) {
                if bounds_overlap(bounds, intervening.union_bounds) {
                    clear_path = false;
                    break;
                }
            }
            if clear_path {
                let batch = &mut batches[batch_idx];
                batch.primitives.push(idx);
                batch.union_bounds = batch.union_bounds.union(&bounds);
                return;
            }
            // Same-key but bounds-overlap-blocked: keep walking
            // backward only if we can still skip past this
            // candidate too. Fall through to the
            // `bounds_overlap` check below.
        }

        // Different key (or matching key but blocked): skip past
        // only if our bounds are disjoint from this candidate.
        if bounds_overlap(bounds, candidate.union_bounds) {
            break;
        }
    }

    batches.push(DrawBatch {
        key,
        primitives: SmallVec::from_slice(&[idx]),
        depths: SmallVec::new(),
        union_bounds: bounds,
        kind: BatchKind::Normal,
    });
}

/// Place a primitive with unknown bounds (audit E4).
///
/// No skip license: the primitive coalesces only with the
/// IMMEDIATELY-preceding batch (same key, `Normal` kind — barriers
/// keep their unconditional stop), otherwise it opens a new batch.
/// Either way the receiving batch's `union_bounds` becomes
/// [`EVERYTHING_BOUNDS`], so later primitives can't skip past it
/// either. Conservative on purpose: a missed merge costs one draw
/// call; a wrong merge reorders blending.
fn place_unbounded_primitive(key: BatchKey, idx: PrimitiveIdx, batches: &mut Vec<DrawBatch>) {
    if let Some(last) = batches.last_mut()
        && last.kind == BatchKind::Normal
        && last.key == key
    {
        last.primitives.push(idx);
        last.union_bounds = EVERYTHING_BOUNDS;
        return;
    }
    batches.push(DrawBatch {
        key,
        primitives: SmallVec::from_slice(&[idx]),
        depths: SmallVec::new(),
        union_bounds: EVERYTHING_BOUNDS,
        kind: BatchKind::Normal,
    });
}

/// Conservative bounds-overlap check. Currently a thin wrapper over
/// [`Rect::intersects`]; pulled out as a function so future refinements
/// (e.g. transform-aware overlap or rounded-rect approximations) have
/// one call site to update.
///
/// The conservative direction is "return true when uncertain" —
/// a false positive only misses a merge; a false negative would
/// allow a visible reorder bug.
#[inline]
fn bounds_overlap(a: Rect, b: Rect) -> bool {
    a.intersects(&b)
}

/// Hard-barrier classifier. Returns `Some(BatchKind::Singleton)` for
/// primitives that must never be reordered or merged. Returns `None`
/// for normal coalescable primitives. Used by [`batch_primitives`]
/// to emit a singleton in one step.
fn barrier_kind_for(prim: &Primitive) -> Option<BatchKind> {
    match prim {
        Primitive::BackdropBlur(_) | Primitive::Shader(_) => Some(BatchKind::Singleton),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    //! Test coverage spans:
    //! - classifier (B.3.2): `pipeline_for` / `texture_for` / opacity
    //!   gating produce the expected `BatchKey` shape per primitive
    //!   variant.
    //! - consecutive-coalesce (B.3.3): adjacent same-key primitives
    //!   merge; key changes flush.
    //! - bounded backward search (B.3.4): Skia's `MAX_LOOKBACK=10`
    //!   window; bounds-disjoint skip-over; barrier abort.
    //! - group recursion (B.3.5): flat indexing across nested groups;
    //!   single-child group bypass; clip-open/close markers.
    //! - boundary-slice hard barriers (Phase C.1.2): markers emitted
    //!   inline with the primitive stream; submission order preserved.

    use std::sync::Arc;

    use super::*;
    use crate::image::ImageDocument;
    use crate::layout::{CornerRadii, Point, Rect};
    use crate::render::primitives::{
        CirclePrimitive, ImagePrimitive, LinePrimitive, PathCommand, PathPrimitive, Primitive,
        RectPrimitive, TextPrimitive,
    };
    use crate::style::{Color, Stroke};

    /// Build an opaque red filled rectangle at the given position /
    /// size. Used by every test in this module.
    pub(super) fn opaque_rect(x: f32, y: f32, w: f32, h: f32) -> Primitive {
        Primitive::Rect(RectPrimitive::new(Rect::from_xywh(x, y, w, h)).fill(Color::RED))
    }

    /// Build a horizontal line covering the given AABB. The endpoints
    /// are picked so the cached stroke-inflated bounds match the
    /// requested rect (used to set up overlap scenarios).
    pub(super) fn line_in(x: f32, y: f32, w: f32, h: f32) -> Primitive {
        let stroke = Stroke::new(Color::BLACK, h);
        Primitive::Line(LinePrimitive::new(
            Point::new(x, y + h / 2.0),
            Point::new(x + w, y + h / 2.0),
            stroke,
        ))
    }

    /// Build a 1×1 RGBA image document for `Primitive::Image` tests.
    pub(super) fn image_document() -> Arc<ImageDocument> {
        Arc::new(ImageDocument::from_bytes(1, 1, 1.0, vec![255_u8; 4]).unwrap())
    }

    /// Build a simple text primitive at the given position.
    pub(super) fn text_at(position: Point, content: &str) -> Primitive {
        Primitive::Text(TextPrimitive::new(content, position))
    }

    /// Build a simple path (3 commands).
    pub(super) fn simple_path() -> Primitive {
        Primitive::Path(PathPrimitive::new(vec![
            PathCommand::MoveTo(Point::new(0.0, 0.0)),
            PathCommand::LineTo(Point::new(10.0, 0.0)),
            PathCommand::LineTo(Point::new(10.0, 10.0)),
        ]))
    }

    #[test]
    fn empty_input_produces_empty_output() {
        assert_eq!(batch_primitives(&[]).len(), 0);
    }

    #[test]
    fn single_primitive_one_batch() {
        let prims = vec![opaque_rect(0.0, 0.0, 50.0, 50.0)];
        let batches = batch_primitives(&prims);
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].primitives.as_slice(), &[0]);
    }

    // ---------- Pipeline classifier (Task B.3.2) ----------

    #[test]
    fn pipeline_for_solid_rect_no_radius_is_unified() {
        let p = opaque_rect(0.0, 0.0, 50.0, 50.0);
        assert_eq!(pipeline_for(&p), PipelineTier::Unified);
    }

    #[test]
    fn pipeline_for_rounded_rect_is_rounded_rect() {
        let p = Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 50.0, 50.0))
                .fill(Color::WHITE)
                .corner_radii(CornerRadii::all(8.0)),
        );
        assert_eq!(pipeline_for(&p), PipelineTier::RoundedRect);
    }

    #[test]
    fn pipeline_for_circle_is_unified() {
        // `tessellate_circle` writes feathered fan/ring polygons into
        // the unified vertex stream (audit E1). Classifying Circle as
        // `RoundedRect` — as this test previously locked in — bound
        // the rounded-rect pipeline + vertex buffer against indices
        // addressing the unified stream, so circles rendered blank.
        let p = Primitive::Circle(CirclePrimitive::circle(Point::new(0.0, 0.0), 10.0));
        assert_eq!(pipeline_for(&p), PipelineTier::Unified);
    }

    #[test]
    fn pipeline_for_line_is_line_aa() {
        let p = line_in(0.0, 0.0, 10.0, 2.0);
        assert_eq!(pipeline_for(&p), PipelineTier::LineAA);
    }

    #[test]
    fn pipeline_for_text_is_unified() {
        // Text glyph quads are atlas-textured rects — `tessellate_text`
        // writes UnifiedVertex records into the unified vertex buffer
        // (with glyph atlas UVs sampled via GLYPH_ATLAS_HANDLE), so
        // the v2 dispatcher MUST classify them as `Unified`. Mis-
        // classifying as `LineAA` (a Phase B-era typo) makes the
        // dispatcher bind the wrong pipeline + vertex buffer and the
        // text renders blank. The legacy path got this right by
        // picking the pipeline from the buffer that received vertices;
        // v2 has to encode it in `pipeline_for` instead.
        let p = text_at(Point::new(0.0, 0.0), "hi");
        assert_eq!(pipeline_for(&p), PipelineTier::Unified);
    }

    #[test]
    fn pipeline_for_path_is_path_aa() {
        assert_eq!(pipeline_for(&simple_path()), PipelineTier::PathAA);
    }

    #[test]
    fn pipeline_for_image_is_image() {
        let p = Primitive::Image(ImagePrimitive::new(
            image_document(),
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        ));
        assert_eq!(pipeline_for(&p), PipelineTier::Image);
    }

    #[test]
    fn pipeline_for_shadow_no_radius_outset_is_unified() {
        // Outset shadow with zero corner radii → `tessellate_shadow`
        // writes plain quad vertices to the unified buffer. The
        // classifier must match.
        use crate::render::primitives::ShadowPrimitive;
        use crate::style::Shadow;
        let s = Primitive::Shadow(ShadowPrimitive::new(
            Rect::from_xywh(0.0, 0.0, 50.0, 50.0),
            CornerRadii::ZERO,
            Shadow {
                offset_x: 2.0,
                offset_y: 2.0,
                blur_radius: 0.0,
                spread_radius: 0.0,
                color: Color::BLACK,
                inset: false,
            },
        ));
        assert_eq!(pipeline_for(&s), PipelineTier::Unified);
    }

    #[test]
    fn pipeline_for_shadow_with_radius_is_rounded_rect() {
        // Outset shadow with a non-zero corner radius routes through
        // `tessellate_rounded_rect_fill` → RoundedRectVertex buffer.
        use crate::render::primitives::ShadowPrimitive;
        use crate::style::Shadow;
        let s = Primitive::Shadow(ShadowPrimitive::new(
            Rect::from_xywh(0.0, 0.0, 50.0, 50.0),
            CornerRadii::all(4.0),
            Shadow {
                offset_x: 0.0,
                offset_y: 0.0,
                blur_radius: 0.0,
                spread_radius: 0.0,
                color: Color::BLACK,
                inset: false,
            },
        ));
        assert_eq!(pipeline_for(&s), PipelineTier::RoundedRect);
    }

    #[test]
    fn pipeline_for_shadow_sharp_outset_with_spread_is_rounded_rect() {
        // `tessellate_shadow` inflates the corner radii by a positive
        // `spread_radius`, so even a sharp-corner outset shadow routes
        // through the rounded-rect SDF when spread > 0. Found by the
        // audit-E1 classifier/tessellator cross-check: classifying it
        // `Unified` bound the unified pipeline against rounded-rect
        // stream indices and the shadow rendered blank.
        use crate::render::primitives::ShadowPrimitive;
        use crate::style::Shadow;
        let s = Primitive::Shadow(ShadowPrimitive::new(
            Rect::from_xywh(0.0, 0.0, 50.0, 50.0),
            CornerRadii::ZERO,
            Shadow {
                offset_x: 2.0,
                offset_y: 2.0,
                blur_radius: 0.0,
                spread_radius: 4.0,
                color: Color::BLACK,
                inset: false,
            },
        ));
        assert_eq!(pipeline_for(&s), PipelineTier::RoundedRect);
    }

    #[test]
    fn pipeline_for_shadow_inset_no_radius_is_rounded_rect() {
        // Inset shadows always render via the rounded-rect SDF
        // regardless of whether the source rect has corner radii.
        use crate::render::primitives::ShadowPrimitive;
        use crate::style::Shadow;
        let s = Primitive::Shadow(ShadowPrimitive::new(
            Rect::from_xywh(0.0, 0.0, 50.0, 50.0),
            CornerRadii::ZERO,
            Shadow {
                offset_x: 0.0,
                offset_y: 0.0,
                blur_radius: 4.0,
                spread_radius: 0.0,
                color: Color::BLACK,
                inset: true,
            },
        ));
        assert_eq!(pipeline_for(&s), PipelineTier::RoundedRect);
    }

    // ---------- Texture classifier (Task B.3.2) ----------

    #[test]
    fn texture_for_solid_rect_is_none() {
        let p = opaque_rect(0.0, 0.0, 50.0, 50.0);
        assert!(texture_for(&p).is_none());
    }

    #[test]
    fn texture_for_text_returns_glyph_atlas_handle() {
        let p = text_at(Point::new(0.0, 0.0), "hi");
        assert_eq!(texture_for(&p), Some(GLYPH_ATLAS_HANDLE));
    }

    #[test]
    fn texture_for_image_returns_document_id() {
        let doc = image_document();
        let expected_id = doc.id();
        let p = Primitive::Image(ImagePrimitive::new(
            doc,
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        ));
        assert_eq!(texture_for(&p), Some(expected_id));
    }

    #[test]
    fn texture_for_two_image_documents_distinct_handles() {
        // Two separately constructed documents must hash to different
        // ids — otherwise the coalescer would erroneously merge them.
        let p1 = Primitive::Image(ImagePrimitive::new(
            image_document(),
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        ));
        let p2 = Primitive::Image(ImagePrimitive::new(
            image_document(),
            Rect::from_xywh(20.0, 0.0, 10.0, 10.0),
        ));
        assert_ne!(texture_for(&p1), texture_for(&p2));
    }

    // ---------- Consecutive-coalesce baseline (Task B.3.3) ----------

    #[test]
    fn two_same_pipeline_non_overlapping_coalesce() {
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),
            opaque_rect(100.0, 0.0, 50.0, 50.0),
        ];
        let batches = batch_primitives(&prims);
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].primitives.as_slice(), &[0, 1]);
        assert_eq!(batches[0].key.pipeline, PipelineTier::Unified);
    }

    #[test]
    fn different_pipelines_dont_coalesce() {
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0), // Unified
            line_in(0.0, 200.0, 50.0, 2.0),    // LineAA
        ];
        let batches = batch_primitives(&prims);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].key.pipeline, PipelineTier::Unified);
        assert_eq!(batches[1].key.pipeline, PipelineTier::LineAA);
    }

    #[test]
    fn backdrop_blur_is_singleton_flushes_current() {
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),
            Primitive::BackdropBlur(crate::render::primitives::BackdropBlurPrimitive::new(
                Rect::from_xywh(0.0, 100.0, 50.0, 50.0),
                CornerRadii::ZERO,
                8.0,
            )),
            opaque_rect(100.0, 0.0, 50.0, 50.0),
        ];
        let batches = batch_primitives(&prims);
        // [Normal rect] [Singleton blur] [Normal rect]
        assert_eq!(batches.len(), 3);
        assert_eq!(batches[0].kind, BatchKind::Normal);
        assert_eq!(batches[1].kind, BatchKind::Singleton);
        assert_eq!(batches[1].key.pipeline, PipelineTier::Backdrop);
        assert_eq!(batches[2].kind, BatchKind::Normal);
    }

    // ---------- Bounded backward search (Task B.3.4) ----------

    #[test]
    fn aba_pattern_first_and_third_coalesce_when_b_doesnt_overlap() {
        // A1 at (0,0,50,50), B at (200,200,50,2) — doesn't overlap A1.
        // A2 at (60,0,50,50) — same Unified pipeline as A1, doesn't
        // overlap B.
        // Consecutive-only: 3 batches.
        // Bounded backward search: A1+A2 coalesce, B alone → 2 batches.
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),
            line_in(200.0, 200.0, 50.0, 2.0),
            opaque_rect(60.0, 0.0, 50.0, 50.0),
        ];
        let batches = batch_primitives(&prims);
        assert_eq!(
            batches.len(),
            2,
            "A1 and A2 should coalesce backward past B"
        );

        // The Unified batch should hold prims 0 and 2 (A1 + A2). The
        // LineAA batch should hold prim 1.
        let unified = batches
            .iter()
            .find(|b| b.key.pipeline == PipelineTier::Unified)
            .expect("Unified batch present");
        assert_eq!(unified.primitives.as_slice(), &[0, 2]);
        let line = batches
            .iter()
            .find(|b| b.key.pipeline == PipelineTier::LineAA)
            .expect("LineAA batch present");
        assert_eq!(line.primitives.as_slice(), &[1]);
    }

    #[test]
    fn aba_pattern_first_and_third_dont_coalesce_when_bounds_overlap() {
        // A1 at (0,0,100,100), B at (50,50,100,100) — overlaps A1.
        // A2 at (60,40,50,50) — y range 40..90, properly overlapping
        // B's y range 50..150 (Rect::intersects is strict, edge
        // contact doesn't count).
        //
        // Backward search must NOT coalesce A1 and A2 because A2
        // overlaps the intervening B (reordering past it would change
        // the painter's-order result).
        let prims = vec![
            opaque_rect(0.0, 0.0, 100.0, 100.0),
            line_in(50.0, 50.0, 100.0, 100.0),
            opaque_rect(60.0, 40.0, 50.0, 50.0),
        ];
        let batches = batch_primitives(&prims);
        assert_eq!(
            batches.len(),
            3,
            "overlap with intervening B blocks A1/A2 coalesce"
        );
    }

    #[test]
    fn key_mismatch_with_overlap_stops_backward_search() {
        // A1 (Unified) at (0,0,100,100); B (LineAA) at (0,0,100,100)
        // — same bounds, different key. C1 (Unified) at (200,0,50,50)
        // — disjoint from B. Backward search from C1 walks past B
        // (bounds disjoint), reaches A1 with matching key, merges.
        //
        // But if C1 bounds overlap B's, the search must stop at B
        // and C1 stays in its own batch.
        let prims_disjoint = vec![
            opaque_rect(0.0, 0.0, 100.0, 100.0),
            line_in(0.0, 0.0, 100.0, 100.0),
            opaque_rect(200.0, 0.0, 50.0, 50.0),
        ];
        let batches = batch_primitives(&prims_disjoint);
        assert_eq!(batches.len(), 2, "A1 and C1 coalesce past B");

        let prims_overlap = vec![
            opaque_rect(0.0, 0.0, 100.0, 100.0),
            line_in(0.0, 0.0, 100.0, 100.0),
            opaque_rect(50.0, 0.0, 50.0, 50.0), // overlaps B
        ];
        let batches = batch_primitives(&prims_overlap);
        assert_eq!(batches.len(), 3, "C1 overlapping B blocks the search");
    }

    #[test]
    fn multiple_skip_past_to_find_match() {
        // A1, B, C, D, A2: A2 must skip past B, C, D (all
        // different-key, all bounds-disjoint with A2) to reach A1.
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),  // A1 Unified
            line_in(0.0, 100.0, 50.0, 2.0),     // B LineAA
            line_in(0.0, 200.0, 50.0, 2.0),     // C LineAA — same key as B
            simple_path_at(0.0, 300.0),         // D PathAA
            opaque_rect(60.0, 0.0, 50.0, 50.0), // A2 Unified — should merge with A1
        ];
        let batches = batch_primitives(&prims);
        // 3 batches: Unified {A1, A2}, LineAA {B, C}, PathAA {D}.
        assert_eq!(batches.len(), 3);
        let unified = batches
            .iter()
            .find(|b| b.key.pipeline == PipelineTier::Unified)
            .unwrap();
        assert_eq!(unified.primitives.as_slice(), &[0, 4]);
    }

    #[test]
    fn singleton_barrier_stops_backward_search() {
        // A1, BackdropBlur singleton, A2 — A2 must NOT merge with A1
        // (the singleton is a hard barrier).
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),
            Primitive::BackdropBlur(crate::render::primitives::BackdropBlurPrimitive::new(
                Rect::from_xywh(500.0, 500.0, 50.0, 50.0),
                CornerRadii::ZERO,
                8.0,
            )),
            opaque_rect(60.0, 0.0, 50.0, 50.0),
        ];
        let batches = batch_primitives(&prims);
        assert_eq!(batches.len(), 3, "barrier blocks A2 from reaching A1");
        assert_eq!(batches[1].kind, BatchKind::Singleton);
    }

    #[test]
    fn lookback_limit_respected() {
        // Place a unique-key seed (Image) at index 0, then 11
        // overlapping rect / line / path primitives at the same
        // bounds so each one opens its own batch (the search hits
        // the previous overlapping batch and breaks). The trailing
        // primitive is a same-document Image far away from the
        // cluster, so its only matching-key candidate is batch 0 —
        // at distance 12, beyond K = 10.
        //
        // Expected: with the trailing prim's batch 0 candidate out
        // of lookback range, the new prim opens its own batch.
        let doc = image_document();
        let cluster_bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        let mut prims = vec![Primitive::Image(ImagePrimitive::new(
            Arc::clone(&doc),
            cluster_bounds,
        ))];

        // 11 overlapping prims at the same bounds, cycling through
        // three pipelines (U, L, P) so each one's backward search
        // sees an overlapping previous batch with mismatching key
        // and breaks immediately. Result: 11 distinct batches.
        for i in 0..11 {
            let prim = match i % 3 {
                0 => Primitive::Rect(RectPrimitive::new(cluster_bounds).fill(Color::RED)),
                1 => line_in(0.0, 0.0, 100.0, 100.0),
                _ => Primitive::Path(PathPrimitive::new(vec![
                    PathCommand::MoveTo(Point::new(0.0, 0.0)),
                    PathCommand::LineTo(Point::new(100.0, 0.0)),
                    PathCommand::LineTo(Point::new(100.0, 100.0)),
                    PathCommand::LineTo(Point::new(0.0, 100.0)),
                ])),
            };
            prims.push(prim);
        }
        // Sanity: 12 prims → 12 batches (no coalescing yet).
        assert_eq!(batch_primitives(&prims).len(), 12);

        // 13th prim: same-document Image (matching key with batch 0),
        // bounds disjoint from the cluster. With K=10 the search
        // reaches batches[3..=12] — none of which are Image. New
        // batch.
        prims.push(Primitive::Image(ImagePrimitive::new(
            Arc::clone(&doc),
            Rect::from_xywh(500.0, 500.0, 50.0, 50.0),
        )));
        let batches = batch_primitives(&prims);
        assert_eq!(
            batches.len(),
            13,
            "K=10 keeps the trailing Image from reaching batch 0"
        );

        // Trim sanity check: remove three intervening prims so the
        // Image candidate at batch 0 sits at distance 9 (within K=10).
        // The trailing Image must NOW merge into batch 0.
        let trimmed: Vec<Primitive> = prims[..9]
            .iter()
            .cloned()
            .chain(std::iter::once(prims.last().cloned().unwrap()))
            .collect();
        let batches = batch_primitives(&trimmed);
        // 9 inputs before the trailing prim → 9 batches; the 10th
        // (trailing Image) merges with batch 0.
        assert_eq!(
            batches.len(),
            9,
            "with batch 0 within K=10 the trailing Image coalesces"
        );
    }

    /// Helper used by the multi-skip test — a tiny path at a given
    /// offset, classifying to `PathAA`.
    pub(super) fn simple_path_at(x: f32, y: f32) -> Primitive {
        Primitive::Path(PathPrimitive::new(vec![
            PathCommand::MoveTo(Point::new(x, y)),
            PathCommand::LineTo(Point::new(x + 10.0, y)),
            PathCommand::LineTo(Point::new(x + 10.0, y + 2.0)),
        ]))
    }

    // ---------- Group recursion + clip barriers (Task B.3.5) ----------

    #[test]
    fn unclipped_group_flattens_into_outer_batches() {
        let group = Primitive::group(vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),
            opaque_rect(60.0, 0.0, 50.0, 50.0),
        ]);
        let prims = vec![
            opaque_rect(0.0, 100.0, 50.0, 50.0),
            group,
            opaque_rect(0.0, 200.0, 50.0, 50.0),
        ];
        let batches = batch_primitives(&prims);
        // All 4 opaque rects (1 outer + 2 in group + 1 outer) should
        // coalesce since they're same pipeline and non-overlapping.
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].primitives.len(), 4);
        assert_eq!(batches[0].key.pipeline, PipelineTier::Unified);
    }

    #[test]
    fn clipped_group_emits_clip_open_close_barriers() {
        let clip = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        let group = Primitive::clipped_group(vec![opaque_rect(10.0, 10.0, 50.0, 50.0)], clip);
        let prims = vec![
            opaque_rect(0.0, 200.0, 50.0, 50.0),
            group,
            opaque_rect(0.0, 300.0, 50.0, 50.0),
        ];
        let batches = batch_primitives(&prims);
        // Expected sequence:
        //   [0] Normal (outer rect)
        //   [1] ClipOpen
        //   [2] Normal (inner rect)
        //   [3] ClipClose
        //   [4] Normal (outer rect after clip)
        // The two outer rects do NOT coalesce — the clip barriers
        // block the backward search.
        assert_eq!(batches.len(), 5);
        assert_eq!(batches[0].kind, BatchKind::Normal);
        assert!(matches!(batches[1].kind, BatchKind::ClipOpen { .. }));
        assert_eq!(batches[2].kind, BatchKind::Normal);
        assert!(matches!(batches[3].kind, BatchKind::ClipClose { .. }));
        assert_eq!(batches[4].kind, BatchKind::Normal);

        // ClipOpen / ClipClose pair up at the same depth.
        let (
            BatchKind::ClipOpen {
                clip: open_clip,
                depth: open_depth,
            },
            BatchKind::ClipClose { depth: close_depth },
        ) = (batches[1].kind, batches[3].kind)
        else {
            panic!("kind mismatch");
        };
        assert_eq!(open_depth, close_depth);
        assert_eq!(open_depth, 1);
        assert_eq!(open_clip, ClipShape::Rect(clip));
    }

    #[test]
    fn single_child_unclipped_group_bypasses_recursion() {
        let group = Primitive::group(vec![opaque_rect(0.0, 0.0, 50.0, 50.0)]);
        let prims = vec![group];
        let batches = batch_primitives(&prims);
        // Should produce 1 batch with 1 primitive — equivalent to
        // passing the single child directly.
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].primitives.len(), 1);
        assert_eq!(batches[0].kind, BatchKind::Normal);
        assert_eq!(batches[0].key.pipeline, PipelineTier::Unified);
    }

    #[test]
    fn flat_indices_increment_through_recursion() {
        // Verifies the depth-first flat-index counter: outer, group
        // children, outer all share one contiguous sequence.
        let group = Primitive::group(vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),
            opaque_rect(60.0, 0.0, 50.0, 50.0),
        ]);
        let prims = vec![
            opaque_rect(0.0, 100.0, 50.0, 50.0), // flat=0
            group,                               // children get flat=1,2
            opaque_rect(0.0, 200.0, 50.0, 50.0), // flat=3
        ];
        let batches = batch_primitives(&prims);
        let mut indices: Vec<PrimitiveIdx> = batches
            .iter()
            .flat_map(|b| b.primitives.iter().copied())
            .collect();
        indices.sort_unstable();
        assert_eq!(indices, vec![0, 1, 2, 3]);
    }

    #[test]
    fn clip_open_close_block_backward_search_across_scope() {
        // Two outer rects bracketing a clipped group whose inner
        // primitive is bounds-disjoint from both outers. The clip
        // markers are hard barriers — the outer rects must not
        // coalesce across the scope even though their bounds are
        // disjoint from everything in between.
        let clip = Rect::from_xywh(500.0, 500.0, 50.0, 50.0);
        let group = Primitive::clipped_group(vec![opaque_rect(510.0, 510.0, 30.0, 30.0)], clip);
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),
            group,
            opaque_rect(60.0, 0.0, 50.0, 50.0),
        ];
        let batches = batch_primitives(&prims);
        assert_eq!(batches.len(), 5);
        // Confirm by looking up the two outer-rect batches: each holds
        // exactly one primitive (no merging across the clip).
        let normal_batches: Vec<&DrawBatch> = batches
            .iter()
            .filter(|b| b.kind == BatchKind::Normal)
            .collect();
        assert_eq!(normal_batches.len(), 3);
        for b in &normal_batches {
            assert_eq!(b.primitives.len(), 1);
        }
    }

    // ---------- Per-primitive depth slot (Task B.5.2) ----------
    //
    // `batch_primitives_with_depth` assigns each primitive a depth
    // value monotonically increasing with its submission index. The
    // depth values are written into a per-batch `depths` array
    // parallel to the batch's `primitives` array.

    #[test]
    fn depth_default_constructor_leaves_depths_empty() {
        let prims = vec![opaque_rect(0.0, 0.0, 50.0, 50.0)];
        let batches = batch_primitives(&prims);
        // `batch_primitives` (no `_with_depth`) leaves depths empty —
        // the depth value is opt-in.
        assert_eq!(batches[0].depths.len(), 0);
    }

    #[test]
    fn depth_slots_assigned_monotonically_in_submission_order() {
        // Three opaque rects bounds-disjoint at distinct positions.
        // Backward-search merges them into a single batch.
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),   // p0
            opaque_rect(60.0, 0.0, 50.0, 50.0),  // p1
            opaque_rect(120.0, 0.0, 50.0, 50.0), // p2
        ];
        let batches = batch_primitives_with_depth(&prims);
        // Collect (primitive_idx, depth) tuples across all batches,
        // sort by primitive_idx, verify depths strictly increase.
        let mut pairs: Vec<(PrimitiveIdx, f32)> = Vec::new();
        for batch in &batches {
            assert_eq!(
                batch.primitives.len(),
                batch.depths.len(),
                "primitives.len() must equal depths.len()"
            );
            for (i, &p_idx) in batch.primitives.iter().enumerate() {
                pairs.push((p_idx, batch.depths[i]));
            }
        }
        pairs.sort_by_key(|p| p.0);
        for window in pairs.windows(2) {
            assert!(
                window[1].1 > window[0].1,
                "depth must increase monotonically with submission order; got {:?}",
                window
            );
        }
    }

    #[test]
    fn depth_at_submission_index_n_is_n_times_epsilon() {
        // Each primitive's depth should be exactly
        // `submission_index * DEPTH_EPSILON`.
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),   // p0 → depth 0 * epsilon
            opaque_rect(60.0, 0.0, 50.0, 50.0),  // p1 → depth 1 * epsilon
            opaque_rect(120.0, 0.0, 50.0, 50.0), // p2 → depth 2 * epsilon
            opaque_rect(180.0, 0.0, 50.0, 50.0), // p3 → depth 3 * epsilon
        ];
        let batches = batch_primitives_with_depth(&prims);
        let mut found: Vec<(PrimitiveIdx, f32)> = batches
            .iter()
            .flat_map(|b| b.primitives.iter().copied().zip(b.depths.iter().copied()))
            .collect();
        found.sort_by_key(|p| p.0);
        for (idx, depth) in &found {
            let expected = (*idx as f32) * DEPTH_EPSILON;
            assert_eq!(
                *depth, expected,
                "primitive at submission index {idx} should have depth {expected}, got {depth}"
            );
        }
    }

    #[test]
    fn depths_preserved_across_backward_search_reordering() {
        // Submission order: A1 Unified, B LineAA, A2 Unified, where A1
        // and A2 coalesce backward past B (bounds-disjoint license,
        // Task B.3.4). Even though A2 ends up in batch[0] (alongside
        // A1) and not batch[1] (with B), its submission index is 2 —
        // it should still receive depth `2 * DEPTH_EPSILON`.
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),  // p0 Unified
            line_in(0.0, 200.0, 50.0, 2.0),     // p1 LineAA
            opaque_rect(60.0, 0.0, 50.0, 50.0), // p2 Unified — coalesces with p0
        ];
        let batches = batch_primitives_with_depth(&prims);
        assert_eq!(batches.len(), 2, "Skia-style coalesce produces 2 batches");

        let unified = batches
            .iter()
            .find(|b| b.key.pipeline == PipelineTier::Unified)
            .expect("Unified batch present");
        // The Unified batch holds p0 and p2 in that order.
        assert_eq!(unified.primitives.as_slice(), &[0, 2]);
        assert_eq!(unified.depths.len(), 2);
        // p0's depth is at position 0; p2's at position 1.
        assert_eq!(unified.depths[0], 0.0);
        assert_eq!(unified.depths[1], 2.0 * DEPTH_EPSILON);

        let line = batches
            .iter()
            .find(|b| b.key.pipeline == PipelineTier::LineAA)
            .expect("LineAA batch present");
        assert_eq!(line.primitives.as_slice(), &[1]);
        assert_eq!(line.depths.as_slice(), &[DEPTH_EPSILON]);
    }

    #[test]
    fn depth_marker_batches_have_empty_depths() {
        // ClipOpen / ClipClose carry no primitive payload, so their
        // depths array should stay empty.
        let clip = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        let group = Primitive::clipped_group(vec![opaque_rect(10.0, 10.0, 50.0, 50.0)], clip);
        let batches = batch_primitives_with_depth(&[group]);
        for batch in &batches {
            if matches!(
                batch.kind,
                BatchKind::ClipOpen { .. } | BatchKind::ClipClose { .. }
            ) {
                assert!(batch.primitives.is_empty());
                assert!(batch.depths.is_empty());
            } else {
                assert_eq!(batch.primitives.len(), batch.depths.len());
            }
        }
    }

    #[test]
    fn depth_epsilon_matches_impeller_kdepthepsilon() {
        // Constants are load-bearing: the depth buffer represents
        // [0, 1), 262_144 = 2^18 primitives per frame. Pin so a
        // future refactor flagrantly changing the value trips here.
        assert_eq!(DEPTH_EPSILON, 1.0 / 262_144.0);
    }

    // ---------- Opaque/translucent split in BatchKey (Task B.5.4) ----------

    /// Build a translucent (alpha < 255) red filled rectangle.
    pub(super) fn translucent_rect(x: f32, y: f32, w: f32, h: f32) -> Primitive {
        Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(x, y, w, h)).fill(Color::rgba(255, 0, 0, 128)),
        )
    }

    #[test]
    fn opaque_and_translucent_dont_coalesce_even_if_same_pipeline_and_texture() {
        // Two solid-color rects: one opaque (alpha 255), one translucent
        // (alpha 128). Same pipeline (Unified), same texture (None) —
        // but they cannot share a batch under Phase B.5.4 because they
        // dispatch through different pipeline variants (Src + depth-
        // write vs SrcOver + no depth-write).
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),
            translucent_rect(60.0, 0.0, 50.0, 50.0),
        ];
        let batches = batch_primitives(&prims);
        assert_eq!(batches.len(), 2);
        assert!(batches[0].key.is_opaque);
        assert!(!batches[1].key.is_opaque);
    }

    #[test]
    fn opaque_batch_marked_opaque_two_opaque_rects() {
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),
            opaque_rect(60.0, 0.0, 50.0, 50.0),
        ];
        let batches = batch_primitives(&prims);
        assert_eq!(batches.len(), 1);
        assert!(batches[0].key.is_opaque);
        assert_eq!(batches[0].primitives.len(), 2);
    }

    #[test]
    fn translucent_batch_marked_not_opaque() {
        let prims = vec![
            translucent_rect(0.0, 0.0, 50.0, 50.0),
            translucent_rect(60.0, 0.0, 50.0, 50.0),
        ];
        let batches = batch_primitives(&prims);
        assert_eq!(batches.len(), 1);
        assert!(!batches[0].key.is_opaque);
    }

    #[test]
    fn primitives_never_classified_opaque_produce_non_opaque_batches() {
        // Text never classifies as opaque (atlas alpha). Even though
        // it's a single batch, is_opaque should be false.
        let prims = vec![text_at(Point::new(10.0, 10.0), "hi")];
        let batches = batch_primitives(&prims);
        assert_eq!(batches.len(), 1);
        assert!(!batches[0].key.is_opaque);
    }

    // ---------- Boundary slice hard-barriers (Task C.1.2) ----------
    //
    // Boundary slices arrive as pre-tessellated geometry from a previous
    // frame's snapshot (cache hit) or as a snapshot target (cache miss).
    // Either way, `batch_sort` must treat them as hard barriers — flush
    // any in-flight coalesced batch, emit a `BatchKind::BoundarySlice`
    // marker carrying the slice's index into the caller-provided
    // `boundary_slices` slice, and resume batching for subsequent
    // primitives. The primitives at indices `[slice.start, slice.end)`
    // are NOT individually batched — the slice's cached vertex data
    // covers them.

    use crate::interaction::ElementId;
    use crate::render::recorded::BoundarySlice;

    fn boundary_slice(boundary_id: ElementId, start: usize, end: usize) -> BoundarySlice {
        // `cache_hit` and `replay_delta` are read by the dispatcher in
        // `render_passes`, not by `batch_sort` — the barrier is
        // emitted regardless. Defaults are arbitrary here.
        BoundarySlice {
            boundary_id,
            capture_id: crate::render::BoundaryCaptureId::next(),
            start,
            end,
            cache_hit: true,
            replay_delta: None,
        }
    }

    #[test]
    fn boundary_slice_is_a_hard_barrier_flushing_current_batch() {
        // Submit: opaque_rect, BoundaryGeometry, opaque_rect
        // Expected output:
        //   batch[0] = Normal(opaque_rect_1)
        //   batch[1] = BoundarySlice marker
        //   batch[2] = Normal(opaque_rect_2)
        // The two opaque rects must NOT coalesce across the boundary
        // barrier even though their pipeline + key match.
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),   // 0
            opaque_rect(100.0, 0.0, 50.0, 50.0), // 1 (covered by slice)
            opaque_rect(200.0, 0.0, 50.0, 50.0), // 2
        ];
        let slices = vec![boundary_slice(ElementId::next_unique(), 1, 2)];
        let batches = batch_primitives_with_boundaries(&prims, &slices);
        assert_eq!(
            batches.len(),
            3,
            "expected pre-slice, slice marker, post-slice; got: {batches:?}"
        );
        assert_eq!(batches[0].kind, BatchKind::Normal);
        assert_eq!(batches[0].primitives.as_slice(), &[0]);
        let BatchKind::BoundarySlice { boundary_idx } = batches[1].kind else {
            panic!(
                "expected BoundarySlice marker at index 1, got {:?}",
                batches[1].kind
            );
        };
        assert_eq!(boundary_idx, 0);
        assert_eq!(batches[2].kind, BatchKind::Normal);
        // Post-slice rect should still get a flat primitive index even
        // though the slice's primitives don't.
        assert!(
            !batches[2].primitives.is_empty(),
            "post-slice batch is empty"
        );
    }

    #[test]
    fn boundary_slices_preserve_submission_order_relative_to_other_primitives() {
        // Submit: A, slice_one (covers idx 1), B, slice_two (covers
        // idx 3), C. Expected emitted order: A, slice_one marker, B,
        // slice_two marker, C. A and C must NOT coalesce together —
        // slice barriers between them block the backward search.
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),   // 0: A
            opaque_rect(100.0, 0.0, 50.0, 50.0), // 1: slice_one content
            opaque_rect(200.0, 0.0, 50.0, 50.0), // 2: B
            opaque_rect(300.0, 0.0, 50.0, 50.0), // 3: slice_two content
            opaque_rect(400.0, 0.0, 50.0, 50.0), // 4: C
        ];
        let slices = vec![
            boundary_slice(ElementId::next_unique(), 1, 2),
            boundary_slice(ElementId::next_unique(), 3, 4),
        ];
        let batches = batch_primitives_with_boundaries(&prims, &slices);

        // Expected 5 batches: A, slice_one, B, slice_two, C.
        assert_eq!(
            batches.len(),
            5,
            "expected 5 batches (A, slice_one, B, slice_two, C); got: {batches:?}"
        );
        assert_eq!(batches[0].kind, BatchKind::Normal);
        assert!(matches!(batches[1].kind, BatchKind::BoundarySlice { .. }));
        assert_eq!(batches[2].kind, BatchKind::Normal);
        assert!(matches!(batches[3].kind, BatchKind::BoundarySlice { .. }));
        assert_eq!(batches[4].kind, BatchKind::Normal);

        // A (batch[0]) and C (batch[4]) must each be in their own
        // Normal batch — the slice barriers prevent backward-search
        // coalesce.
        assert_eq!(batches[0].primitives.len(), 1, "A is alone");
        assert_eq!(batches[4].primitives.len(), 1, "C is alone");

        // Boundary indices into the slices array.
        let BatchKind::BoundarySlice {
            boundary_idx: first_idx,
        } = batches[1].kind
        else {
            panic!("batch[1] not BoundarySlice");
        };
        let BatchKind::BoundarySlice {
            boundary_idx: second_idx,
        } = batches[3].kind
        else {
            panic!("batch[3] not BoundarySlice");
        };
        assert_eq!(first_idx, 0);
        assert_eq!(second_idx, 1);
    }

    // ---------- Group-with-effect hard-barriers (Task C.1.3) ----------
    //
    // `Primitive::Group` carrying a [`GroupEffect`] (Blur, Composite,
    // Shader, Mask, etc.) is a hard barrier in `batch_sort` — flush
    // any in-flight coalesced batch, emit a `BatchKind::EffectGroup`
    // marker carrying the flat index of the group primitive itself,
    // and resume batching for subsequent primitives. Children of the
    // group are NOT visited and consume no flat indices — they're
    // handled at dispatch time inside the scratch-pass helper
    // (`tessellate_group_primitive`).

    /// Build an opaque red filled rectangle as a single child of an
    /// effect-group.
    fn blur_group_around(child: Primitive, radius: f32) -> Primitive {
        Primitive::blur_group(vec![child], radius)
    }

    fn compositing_group_around(child: Primitive) -> Primitive {
        Primitive::compositing_group(vec![child])
    }

    #[test]
    fn group_with_blur_effect_emits_effect_group_marker() {
        // A single Group(Blur(...)) wrapping one rect. The Group must
        // emit a single `EffectGroup` marker; the inner rect must NOT
        // produce its own batch (children of an effect group are
        // handled by the dispatcher's scratch helper, not the outer
        // batch_sort).
        let prims = vec![blur_group_around(opaque_rect(0.0, 0.0, 50.0, 50.0), 4.0)];
        let batches = batch_primitives(&prims);
        assert_eq!(
            batches.len(),
            1,
            "expected exactly one EffectGroup marker; got {batches:?}"
        );
        let BatchKind::EffectGroup { prim_idx } = batches[0].kind else {
            panic!(
                "expected batches[0] to be EffectGroup, got {:?}",
                batches[0].kind
            );
        };
        assert_eq!(prim_idx, 0, "the only primitive is at flat index 0");
        assert_eq!(
            batches[0].primitives.as_slice(),
            &[0],
            "EffectGroup carries one flat-index slot for depth assignment"
        );
    }

    #[test]
    fn group_with_compositing_effect_emits_effect_group_marker() {
        // Same as the blur test but with `GroupEffect::Composite` —
        // exercise the second effect variant to confirm the marker
        // emission isn't gated on the specific effect value.
        let prims = vec![compositing_group_around(opaque_rect(0.0, 0.0, 50.0, 50.0))];
        let batches = batch_primitives(&prims);
        assert_eq!(batches.len(), 1);
        assert!(matches!(batches[0].kind, BatchKind::EffectGroup { .. }));
    }

    #[test]
    fn effect_group_is_a_hard_barrier_flushing_current_batch() {
        // Submit: opaque_rect, effect_group, opaque_rect. The two
        // opaque rects must NOT coalesce across the effect-group
        // barrier even though their pipeline + key match — `EffectGroup`
        // is a hard barrier (analogous to Singleton / BoundarySlice).
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),
            blur_group_around(opaque_rect(100.0, 0.0, 50.0, 50.0), 4.0),
            opaque_rect(200.0, 0.0, 50.0, 50.0),
        ];
        let batches = batch_primitives(&prims);
        // Expected 3 batches: Normal(pre), EffectGroup, Normal(post).
        // The two outer rects do NOT merge across the barrier.
        assert_eq!(
            batches.len(),
            3,
            "expected pre-effect, marker, post-effect; got: {batches:?}"
        );
        assert_eq!(batches[0].kind, BatchKind::Normal);
        assert!(matches!(batches[1].kind, BatchKind::EffectGroup { .. }));
        assert_eq!(batches[2].kind, BatchKind::Normal);
        assert_eq!(batches[0].primitives.len(), 1, "pre-effect rect alone");
        assert_eq!(batches[2].primitives.len(), 1, "post-effect rect alone");
    }

    #[test]
    fn effect_group_children_do_not_consume_outer_flat_indices() {
        // A group with effect wrapping THREE rects sits between two
        // outer rects. The outer flat-index counter must allocate ONE
        // slot for the effect-group marker — NOT three for the inner
        // rects. The two outer rects therefore get flat indices 0 and
        // 2; the effect group gets flat index 1.
        let group_with_three_children = Primitive::blur_group(
            vec![
                opaque_rect(100.0, 0.0, 50.0, 50.0),
                opaque_rect(160.0, 0.0, 50.0, 50.0),
                opaque_rect(220.0, 0.0, 50.0, 50.0),
            ],
            4.0,
        );
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),
            group_with_three_children,
            opaque_rect(400.0, 0.0, 50.0, 50.0),
        ];
        let batches = batch_primitives(&prims);
        assert_eq!(batches.len(), 3, "pre, marker, post: {batches:?}");

        // Collect all flat indices emitted by the outer batch_sort.
        // They should be exactly {0, 1, 2} — one per emitted batch.
        let mut indices: Vec<PrimitiveIdx> = batches
            .iter()
            .flat_map(|b| b.primitives.iter().copied())
            .collect();
        indices.sort_unstable();
        assert_eq!(
            indices,
            vec![0, 1, 2],
            "outer flat indices must be 0, 1, 2 — the effect group's \
             3 inner rects must NOT consume flat-index slots"
        );

        // The middle batch (effect-group marker) must have prim_idx = 1.
        let BatchKind::EffectGroup { prim_idx } = batches[1].kind else {
            panic!("batches[1] is not EffectGroup: {:?}", batches[1].kind);
        };
        assert_eq!(prim_idx, 1);
    }

    #[test]
    fn effect_group_marker_gets_one_depth_slot() {
        // `batch_primitives_with_depth_and_boundaries` should pre-size
        // the depths array per batch. `EffectGroup` carries exactly
        // one flat-index slot, so its depths array must have length 1
        // and reflect the painter's-order position of the group
        // primitive in the outer stream.
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),
            blur_group_around(opaque_rect(100.0, 0.0, 50.0, 50.0), 4.0),
            opaque_rect(200.0, 0.0, 50.0, 50.0),
        ];
        let batches = batch_primitives_with_depth(&prims);
        assert_eq!(batches.len(), 3);

        // Find the EffectGroup marker batch.
        let eg_batch = batches
            .iter()
            .find(|b| matches!(b.kind, BatchKind::EffectGroup { .. }))
            .expect("EffectGroup batch present");
        assert_eq!(eg_batch.primitives.len(), 1);
        assert_eq!(eg_batch.depths.len(), 1);
        // The effect group is the second primitive in submission order;
        // its depth should be `1 * DEPTH_EPSILON`.
        assert_eq!(eg_batch.depths[0], DEPTH_EPSILON);
    }

    #[test]
    fn flat_prims_resolves_indices_for_unclipped_multi_child_group_children() {
        // Phase C.1.3.5 regression. A non-effect Group with multiple
        // children flattens its children into the outer batch_sort
        // stream — each child consumes a flat-index slot, but the
        // children are NOT present at the OUTER `prims` level. The
        // dispatcher used to resolve indices via `prims[i]` which
        // panicked once `i` exceeded `prims.len()`.
        //
        // After C.1.3.5, the new
        // `batch_primitives_with_depth_and_boundaries_flat` returns a
        // parallel `flat_prims` Vec; `flat_prims[i]` is always the
        // primitive that index `i` refers to, including children of
        // non-effect Groups.
        //
        // This was the production panic in client-terminal: chart
        // scenes routinely have multi-child unclipped Groups
        // (HStack/VStack/ZStack), and the v2 dispatch crashed on the
        // first batch whose primitive index landed inside such a
        // Group's child range.
        let outer_a = opaque_rect(0.0, 0.0, 50.0, 50.0);
        let inner_a = opaque_rect(100.0, 0.0, 50.0, 50.0);
        let inner_b = opaque_rect(160.0, 0.0, 50.0, 50.0);
        let inner_c = opaque_rect(220.0, 0.0, 50.0, 50.0);
        // Unclipped, no effect — multi-child Group flattens children
        // into outer stream.
        let group = Primitive::group(vec![inner_a.clone(), inner_b.clone(), inner_c.clone()]);
        let outer_b = opaque_rect(400.0, 0.0, 50.0, 50.0);
        let prims = vec![outer_a.clone(), group, outer_b.clone()];

        // The outer slice has 3 elements; the flat counter walks
        // depth-first and emits 5 indexed primitives: outer_a (0),
        // inner_a (1), inner_b (2), inner_c (3), outer_b (4). Before
        // C.1.3.5, indices 1..=4 would have been resolved against
        // `prims[i]` and indices 3..=4 would have panicked since
        // prims.len() == 3.
        let (batches, flat_prims) = batch_primitives_with_depth_and_boundaries_flat(&prims, &[]);

        // flat_prims should have exactly 5 entries — one per
        // index-consuming primitive in the depth-first walk.
        assert_eq!(
            flat_prims.len(),
            5,
            "flat_prims should have one entry per index-consuming primitive; \
             got {} entries: {flat_prims:?}",
            flat_prims.len()
        );

        // The flat order is depth-first: outer_a, inner_a, inner_b,
        // inner_c, outer_b. Verify by bounds (each rect has a unique
        // position).
        assert_eq!(flat_prims[0].bounds(), outer_a.bounds());
        assert_eq!(flat_prims[1].bounds(), inner_a.bounds());
        assert_eq!(flat_prims[2].bounds(), inner_b.bounds());
        assert_eq!(flat_prims[3].bounds(), inner_c.bounds());
        assert_eq!(flat_prims[4].bounds(), outer_b.bounds());

        // Every flat index emitted by any batch must be a valid index
        // into flat_prims. Before C.1.3.5 this invariant didn't hold
        // for nested-Group children.
        for batch in &batches {
            for &idx in &batch.primitives {
                assert!(
                    idx < flat_prims.len(),
                    "batch primitive index {idx} out of bounds for \
                     flat_prims (len {})",
                    flat_prims.len()
                );
            }
        }
    }

    #[test]
    fn effect_group_bounds_use_cached_aabb() {
        // The marker's `union_bounds` should reflect the group's
        // cached AABB (children union, optionally outset by effect
        // padding). Use a blur with a small radius so the padding is
        // non-zero — confirms we're going through `cached_aabb`, not
        // a fresh union of leaves.
        let inner_rect = opaque_rect(100.0, 100.0, 50.0, 50.0);
        let radius = 4.0;
        let group = Primitive::blur_group(vec![inner_rect.clone()], radius);
        // The group's AABB outsets the children by the blur padding
        // (`radius.ceil()` per `GroupEffect::padding`).
        let expected_inner = inner_rect.bounds().unwrap();
        let expected_with_padding =
            expected_inner.outset(crate::layout::EdgeInsets::all(radius.ceil()));

        let batches = batch_primitives(&[group]);
        assert_eq!(batches.len(), 1);
        assert!(matches!(batches[0].kind, BatchKind::EffectGroup { .. }));
        assert_eq!(
            batches[0].union_bounds, expected_with_padding,
            "EffectGroup union_bounds should match the group's cached AABB \
             (outset by effect padding)"
        );
    }

    #[test]
    fn effect_groups_preserve_submission_order_relative_to_other_primitives() {
        // Submit: A, eg_one, B, eg_two, C. Expected emitted order: A,
        // eg_one marker, B, eg_two marker, C. A and C must NOT
        // coalesce together — effect-group barriers between them block
        // the backward search.
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),                             // A
            blur_group_around(opaque_rect(100.0, 0.0, 50.0, 50.0), 4.0),   // eg_one
            opaque_rect(200.0, 0.0, 50.0, 50.0),                           // B
            compositing_group_around(opaque_rect(300.0, 0.0, 50.0, 50.0)), // eg_two
            opaque_rect(400.0, 0.0, 50.0, 50.0),                           // C
        ];
        let batches = batch_primitives(&prims);
        assert_eq!(
            batches.len(),
            5,
            "expected 5 batches (A, eg_one, B, eg_two, C); got: {batches:?}"
        );
        assert_eq!(batches[0].kind, BatchKind::Normal);
        assert!(matches!(batches[1].kind, BatchKind::EffectGroup { .. }));
        assert_eq!(batches[2].kind, BatchKind::Normal);
        assert!(matches!(batches[3].kind, BatchKind::EffectGroup { .. }));
        assert_eq!(batches[4].kind, BatchKind::Normal);

        // A (batch[0]) and C (batch[4]) must each be in their own
        // Normal batch — the effect-group barriers prevent
        // backward-search coalesce across them.
        assert_eq!(batches[0].primitives.len(), 1, "A is alone");
        assert_eq!(batches[4].primitives.len(), 1, "C is alone");

        // Prim indices in the markers point at the outer slice positions
        // of the effect groups (1 and 3).
        let BatchKind::EffectGroup {
            prim_idx: first_idx,
        } = batches[1].kind
        else {
            panic!("batch[1] not EffectGroup");
        };
        let BatchKind::EffectGroup {
            prim_idx: second_idx,
        } = batches[3].kind
        else {
            panic!("batch[3] not EffectGroup");
        };
        assert_eq!(first_idx, 1);
        assert_eq!(second_idx, 3);
    }

    #[test]
    fn single_child_group_with_effect_does_not_bypass() {
        // The single-child unclipped bypass arm
        // (`CanPassBeDrawnDirectly`) MUST NOT swallow a Group that
        // carries an effect. The effect is paint-meaningful (it
        // changes pixel output via scratch compositing), so the
        // bypass would silently lose the effect.
        let prims = vec![Primitive::blur_group(
            vec![opaque_rect(0.0, 0.0, 50.0, 50.0)],
            4.0,
        )];
        let batches = batch_primitives(&prims);
        assert_eq!(batches.len(), 1);
        assert!(
            matches!(batches[0].kind, BatchKind::EffectGroup { .. }),
            "single-child effect group must emit an EffectGroup marker, \
             not bypass to its child as a Normal batch — got {:?}",
            batches[0].kind
        );
    }

    // ---------- Audit E4: unbounded (text) primitives ----------
    //
    // `Primitive::Text::bounds()` is `None` (measurement needs the
    // text system). The coalescer's reordering license is
    // bounds-DISJOINTNESS, and `Rect::intersects` is strict — so a
    // `Rect::ZERO` stand-in "overlaps nothing" and inverts the safe
    // convention (`occlusion.rs` treats `None` as "potentially
    // everywhere"). Depth can't repair a wrong merge: translucent
    // batches don't write depth, so blend order IS batch order.
    // (`translucent_rect` helper shared with the B.5.4 tests above.)

    #[test]
    fn text_does_not_skip_backward_past_a_translucent_rect() {
        // Submission: glyphs, a translucent highlight rect drawn over
        // them, more glyphs drawn ON TOP of the highlight. The second
        // text's bounds are unknown — merging it backward into the
        // first text batch would draw it UNDER the highlight.
        let prims = vec![
            text_at(Point::new(10.0, 5.0), "a"),
            translucent_rect(0.0, 0.0, 100.0, 20.0),
            text_at(Point::new(12.0, 5.0), "b"),
        ];
        let batches = batch_primitives(&prims);
        assert_eq!(
            batches.len(),
            3,
            "text after an overlapping translucent rect must open its own \
             batch, not merge backward past the rect; got {batches:?}"
        );
        assert_eq!(batches[0].primitives.as_slice(), &[0]);
        assert_eq!(batches[1].primitives.as_slice(), &[1]);
        assert_eq!(batches[2].primitives.as_slice(), &[2]);
    }

    #[test]
    fn translucent_rect_does_not_skip_backward_past_a_text_batch() {
        // Symmetric direction: the text batch's union bounds must be
        // conservative-everything so a later same-key rect can't skip
        // past it and draw under glyphs it was submitted above.
        let prims = vec![
            translucent_rect(0.0, 0.0, 50.0, 20.0),
            text_at(Point::new(10.0, 5.0), "hi"),
            translucent_rect(0.0, 0.0, 50.0, 20.0),
        ];
        let batches = batch_primitives(&prims);
        assert_eq!(
            batches.len(),
            3,
            "translucent rect after a text batch must not merge backward \
             past it; got {batches:?}"
        );
        assert_eq!(batches[0].primitives.as_slice(), &[0]);
        assert_eq!(batches[1].primitives.as_slice(), &[1]);
        assert_eq!(batches[2].primitives.as_slice(), &[2]);
    }

    #[test]
    fn text_does_not_skip_past_visually_distant_batches_either() {
        // Conservative by construction: even when the intervening
        // batch LOOKS far away, the text's true extent is unknown to
        // the batcher, so the skip license never applies.
        let prims = vec![
            text_at(Point::new(0.0, 0.0), "a"),
            opaque_rect(500.0, 500.0, 10.0, 10.0),
            text_at(Point::new(1.0, 0.0), "b"),
        ];
        let batches = batch_primitives(&prims);
        assert_eq!(
            batches.len(),
            3,
            "unbounded text must coalesce only with the immediately \
             preceding batch; got {batches:?}"
        );
    }

    #[test]
    fn consecutive_texts_still_coalesce() {
        // The conservative rule must not cost the common case: glyph
        // runs submitted back-to-back share one draw call.
        let prims = vec![
            text_at(Point::new(0.0, 0.0), "a"),
            text_at(Point::new(20.0, 0.0), "b"),
        ];
        let batches = batch_primitives(&prims);
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].primitives.as_slice(), &[0, 1]);
    }

    #[test]
    fn text_batch_union_bounds_overlap_everything() {
        // The union bounds of any batch holding an unbounded primitive
        // must be conservative-everything, so the skip license never
        // applies against it — probe with a rect far outside any
        // plausible glyph extent.
        let prims = vec![
            text_at(Point::new(0.0, 0.0), "a"),
            text_at(Point::new(20.0, 0.0), "b"),
        ];
        let batches = batch_primitives(&prims);
        assert_eq!(batches.len(), 1);
        let far_probe = Rect::from_xywh(1.0e7, 1.0e7, 10.0, 10.0);
        assert!(
            batches[0].union_bounds.intersects(&far_probe),
            "a text batch's union bounds must overlap everything \
             (got {:?})",
            batches[0].union_bounds
        );
    }

    // ---------- E8(a): depth-slot saturation ----------

    /// Audit E8(a): the per-primitive depth ramp advances by
    /// `DEPTH_EPSILON` with no clamp — primitive #262,145 lands at
    /// z = 1.0 and beyond, outside the `[0, 1)` range the depth ramp
    /// is allowed to occupy, so the rasterizer clips it and the
    /// primitive silently vanishes. Below the cap the math is exact
    /// (every `k * 2⁻¹⁸` with `k ≤ 2¹⁸` is exactly representable, so
    /// the running `+=` never drifts); at and past the cap the depth
    /// must saturate at `1.0 - DEPTH_EPSILON` — drawn at a degraded
    /// (shared) depth, never dropped.
    #[test]
    fn depth_ramp_clamps_at_slot_capacity_instead_of_leaving_unit_range() {
        const SLOTS: usize = 262_144; // 1 / DEPTH_EPSILON
        // Identical key + bounds ⇒ every primitive coalesces into the
        // single trailing batch (merge-into-last is O(1)), keeping the
        // test fast, and `depths` ends up in submission order.
        let prims: Vec<Primitive> = (0..SLOTS + 2)
            .map(|_| opaque_rect(0.0, 0.0, 1.0, 1.0))
            .collect();
        let (batches, _flat) = batch_primitives_with_depth_and_boundaries_flat(&prims, &[]);
        assert_eq!(batches.len(), 1, "identical rects must share one batch");
        let depths = &batches[0].depths;
        assert_eq!(depths.len(), SLOTS + 2);

        // Below the cap: exact ramp.
        assert_eq!(depths[0], 0.0);
        assert_eq!(
            depths[SLOTS - 1],
            1.0 - DEPTH_EPSILON,
            "the 262,144th primitive draws at exactly 1.0 - ε"
        );
        // At / past the cap: clamped, never ≥ 1.0 (which would clip).
        assert!(
            depths[SLOTS] <= 1.0 - DEPTH_EPSILON,
            "the 262,145th primitive must clamp to 1.0 - ε, not clip \
             (got {})",
            depths[SLOTS]
        );
        assert!(
            depths[SLOTS + 1] <= 1.0 - DEPTH_EPSILON,
            "every saturated primitive clamps (got {})",
            depths[SLOTS + 1]
        );
        // Monotone non-decreasing across the clamp point.
        assert!(depths[SLOTS] >= depths[SLOTS - 1]);
        assert!(depths[SLOTS + 1] >= depths[SLOTS]);
    }

    // ---------- E6: zero-deep-clone batching path ----------

    /// Representative mixed scene mirroring a dashboard-ish frame:
    /// solid + rounded rects, text runs, AA lines, paths, nested
    /// unclipped groups and one clipped group.
    fn representative_scene() -> Vec<Primitive> {
        use crate::render::primitives::GroupPrimitive;
        let mut prims: Vec<Primitive> = Vec::new();
        for i in 0..120 {
            let x = (i % 12) as f32 * 60.0;
            let y = (i / 12) as f32 * 40.0;
            if i % 3 == 0 {
                prims.push(Primitive::Rect(
                    RectPrimitive::new(Rect::from_xywh(x, y, 50.0, 30.0))
                        .fill(Color::rgba(30, 30, 46, 255))
                        .corner_radii(CornerRadii::all(4.0)),
                ));
            } else {
                prims.push(opaque_rect(x, y, 50.0, 30.0));
            }
        }
        for i in 0..40 {
            prims.push(text_at(
                Point::new((i % 8) as f32 * 90.0, 600.0 + (i / 8) as f32 * 20.0),
                "label 1,234.56",
            ));
        }
        for i in 0..20 {
            prims.push(line_in(0.0, 700.0 + i as f32 * 4.0, 720.0, 2.0));
        }
        for _ in 0..10 {
            prims.push(simple_path());
        }
        for g in 0..8 {
            let children: Vec<Primitive> = (0..5)
                .map(|c| opaque_rect(g as f32 * 80.0, 800.0 + c as f32 * 10.0, 70.0, 8.0))
                .collect();
            prims.push(Primitive::Group(GroupPrimitive::with_primitives(children)));
        }
        prims.push(Primitive::Group(
            GroupPrimitive::with_primitives(vec![
                opaque_rect(0.0, 900.0, 100.0, 100.0),
                text_at(Point::new(10.0, 910.0), "clipped"),
            ])
            .clip(Rect::from_xywh(0.0, 900.0, 90.0, 90.0)),
        ));
        prims
    }

    /// E6 contract: `flat_prims` entries are references INTO the input
    /// slice — top-level leaves point at the slice elements themselves,
    /// group children point inside their parent's child Vec. No entry
    /// is a clone. Pointer identity is the strongest possible assertion
    /// here: it fails for any future change that reintroduces a copy.
    #[test]
    fn flat_prims_entries_are_references_into_the_input_stream() {
        use crate::render::primitives::GroupPrimitive;
        let leaf_a = opaque_rect(0.0, 0.0, 10.0, 10.0);
        let child = opaque_rect(100.0, 0.0, 10.0, 10.0);
        let group = Primitive::Group(GroupPrimitive::with_primitives(vec![
            child,
            opaque_rect(120.0, 0.0, 10.0, 10.0),
        ]));
        let leaf_b = text_at(Point::new(0.0, 50.0), "tail");
        let prims = vec![leaf_a, group, leaf_b];

        let (_batches, flat_prims) = batch_primitives_with_depth_and_boundaries_flat(&prims, &[]);

        assert_eq!(flat_prims.len(), 4, "2 leaves + 2 group children");
        assert!(
            std::ptr::eq(flat_prims[0], &raw const prims[0]),
            "flat_prims[0] must be a reference to the input leaf, not a clone"
        );
        let Primitive::Group(g) = &prims[1] else {
            panic!("expected group at input index 1");
        };
        assert!(
            std::ptr::eq(flat_prims[1], &raw const g.primitives[0]),
            "group child must be borrowed through its parent, not cloned"
        );
        assert!(
            std::ptr::eq(flat_prims[2], &raw const g.primitives[1]),
            "second group child must be borrowed through its parent, not cloned"
        );
        assert!(
            std::ptr::eq(flat_prims[3], &raw const prims[2]),
            "flat_prims[3] must be a reference to the trailing text leaf"
        );
    }

    /// E6 alloc budget, occlusion arm (mirrors `render_source_v2` step
    /// 1+2 with no boundary slices): `remove_occluded` borrows and the
    /// flat list holds references, so the whole batching path performs
    /// only bookkeeping allocations (batches vec, depth slots,
    /// flat_prims vec, depth-assignment scratch) — bounded well below
    /// one allocation per primitive. The pre-E6 path deep-cloned the
    /// display list twice: 92 allocs / 323,231 bytes on this scene.
    ///
    /// Live guard: kui's lib-test binary installs the counting
    /// allocator (`lib.rs`, audit E7) and the delta is thread-local,
    /// so the budget is enforced on every `cargo test` run.
    #[test]
    fn batching_path_alloc_budget_occlusion_arm() {
        use crate::alloc_counter::AllocSnapshot;
        use crate::render::gpu::unified::occlusion;
        let prims = representative_scene();
        let before = AllocSnapshot::current_thread();
        let pruned = occlusion::remove_occluded(&prims);
        let (batches, flat_prims) = batch_primitives_with_depth_and_boundaries_flat(&pruned, &[]);
        let delta = AllocSnapshot::current_thread().delta_since(before);
        eprintln!(
            "E6 occlusion-arm: allocs={} alloc_bytes={}",
            delta.allocs, delta.alloc_bytes
        );
        assert!(
            matches!(pruned, std::borrow::Cow::Borrowed(_)),
            "nothing in the scene is fully occluded — remove_occluded must \
             return Cow::Borrowed (zero clones)"
        );
        assert!(
            delta.allocs <= 40,
            "expected ≤ 40 bookkeeping allocations through the batching path (got {}; pre-E6 deep-clone baseline was 92)",
            delta.allocs
        );
        assert!(
            delta.alloc_bytes <= 64 * 1024,
            "expected ≤ 64 KiB through the batching path (got {}; pre-E6 deep-clone baseline was 323,231 B)",
            delta.alloc_bytes
        );
        assert!(batches.len() > 1, "scene must produce real batches");
        assert_eq!(flat_prims.len(), 232, "scene leaf count");
    }

    /// E6 alloc budget, boundary arm (mirrors `render_source_v2` step
    /// 1+2 with boundary slices present): the pre-E6 code cloned the
    /// whole display list here despite never mutating it — 59 allocs /
    /// 165,231 bytes on this scene. Now the stream is borrowed
    /// directly.
    ///
    /// Live guard: enforced on every `cargo test` run via the lib-test
    /// counting allocator and a thread-local delta (audit E7).
    #[test]
    fn batching_path_alloc_budget_boundary_arm() {
        use crate::alloc_counter::AllocSnapshot;
        let prims = representative_scene();
        let slices = vec![boundary_slice(ElementId::next_unique(), 0, 10)];
        let before = AllocSnapshot::current_thread();
        let (batches, flat_prims) =
            batch_primitives_with_depth_and_boundaries_flat(&prims, &slices);
        let delta = AllocSnapshot::current_thread().delta_since(before);
        eprintln!(
            "E6 boundary-arm: allocs={} alloc_bytes={}",
            delta.allocs, delta.alloc_bytes
        );
        assert!(
            delta.allocs <= 40,
            "expected ≤ 40 bookkeeping allocations through the batching path (got {}; pre-E6 deep-clone baseline was 59)",
            delta.allocs
        );
        assert!(
            delta.alloc_bytes <= 64 * 1024,
            "expected ≤ 64 KiB through the batching path (got {}; pre-E6 deep-clone baseline was 165,231 B)",
            delta.alloc_bytes
        );
        assert!(
            matches!(
                batches[0].kind,
                BatchKind::BoundarySlice { boundary_idx: 0 }
            ),
            "slice marker must lead the batch stream"
        );
        assert_eq!(
            flat_prims.len(),
            222,
            "scene leaf count minus the 10 sliced prims"
        );
    }
}
