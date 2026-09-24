//! Boundary-slice tessellation: handing cached CPU-walked geometry, snapshotting walks back to the GPU.

//! Unified tessellation-based GPU renderer.
//!
//! This renderer converts all primitives (rectangles, circles, lines, text) into
//! triangles with a unified vertex format, then renders them in ordered scissor
//! batches. This fixes z-ordering issues between different primitive types that
//! occur with the multi-pipeline approach while keeping clipping on the GPU
//! scissor path instead of in the fragment shader.
//!
//! # Architecture
//!
//! ```text
//! Primitives → Tessellation → Unified Vertex Buffer → Ordered Scissor Batches
//! ```
//!
//! All geometry uses the same shader and samples from a unified texture atlas:
//! - Solid colors: UV points to white pixel region
//! - Text glyphs: UV points to rasterized glyph in atlas

use crate::layout::Size;

use super::super::types::{LineAAVertex, PathAAVertex, RoundedRectVertex, UnifiedVertex};
use crate::render::{BoundarySlice, Primitive};

use super::boundary_buffers;
use super::boundary_cache::{
    BoundaryGeometryCache, CacheVersion, CachedSegment, SnapshotState, slice_is_cacheable,
};
use super::support::{ClipScissor, DrawBatch, GeometryPipeline, ScissorRect};
use super::{UnifiedRenderer, min_max_index};

impl UnifiedRenderer {
    /// Try to replay a cached tessellation for `slice`, or snapshot the
    /// new tessellation into the cache, depending on the slice's
    /// `cache_hit` flag and whether a matching cache entry exists.
    ///
    /// A slice preserved under a clip (audit C-020) covers exactly one
    /// clip-only `Group` wrapper; it is unwrapped first, so
    /// cacheability is judged on the wrapper's children with the
    /// wrapper's clip as the scissor.
    ///
    /// Returns `true` when the slice was handled here (either replayed or
    /// snapshotted-and-tessellated); the caller advances past it. Returns
    /// `false` when the slice's body is not cacheable (contains images,
    /// nested groups, or other non-deterministic primitives) — the
    /// caller then proceeds with the standard per-primitive path.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_handle_boundary_slice(
        &mut self,
        slice: &BoundarySlice,
        primitives: &[Primitive],
        white_uv: [f32; 2],
        scale_factor: f32,
        clip_rect: [f32; 4],
        viewport: Size,
        vertices: &mut Vec<UnifiedVertex>,
        rounded_rect_vertices: &mut Vec<RoundedRectVertex>,
        line_aa_vertices: &mut Vec<LineAAVertex>,
        path_aa_vertices: &mut Vec<PathAAVertex>,
        indices: &mut Vec<u32>,
        batches: &mut Vec<DrawBatch>,
        cache_version: CacheVersion,
    ) -> bool {
        // audit C-020: a boundary recorded under an open clip arrives
        // as ONE clip-only Group wrapper — `pop_clip` preserves the
        // slice as its own clipped group and remaps the range to cover
        // exactly it. Unwrap to the innermost such wrapper: the
        // children become the retained-geometry body, and the wrapper's
        // clip (already the full effective stack intersection at record
        // time, in logical px) becomes the replay scissor and the
        // snapshot tessellation clip. Root-level slices leave both
        // untouched.
        let mut body: &[Primitive] = &primitives[slice.start..slice.end];
        let mut effective_clip = clip_rect;
        while let [Primitive::Group(group)] = body {
            if group.effect.is_some() {
                break;
            }
            let Some(clip) = group.clip else { break };
            effective_clip = intersect_clip_rects(
                effective_clip,
                [
                    clip.left() * scale_factor,
                    clip.top() * scale_factor,
                    clip.right() * scale_factor,
                    clip.bottom() * scale_factor,
                ],
            );
            body = &group.primitives;
        }

        if !slice_is_cacheable(body, 0, body.len()) {
            return false;
        }

        // Phase 4 only engages when the caller flags `cache_hit=true`,
        // signalling that the slice is expected to be byte-identical
        // to the previous frame's emission. When `cache_hit=false`
        // the boundary's primitives are animated (or first-frame), in
        // which case promoting to a GPU slot every frame is pure tax
        // — the snapshot writes never amortize and we'd pay 6+ tiny
        // `write_buffer` calls per slice. Returning `false` lets the
        // outer tessellation loop drive the primitives through the
        // dynamic vertex buffer at no cache cost.
        //
        // The first cache-hit frame after an animation settles will
        // see `cache_hit=true` here with no entry yet — that's where
        // the snapshot path engages and populates the cache for
        // subsequent replay frames.
        if !slice.cache_hit {
            return false;
        }

        // Replay path: emit `DrawBatch::BoundaryGeometry` directly
        // against retained GPU slots. No CPU memcpy, no vertex/index
        // appending — the draw loop binds the boundary buffer and
        // fetches the slot's geometry.
        let clip_scissor = match ScissorRect::from_clip(effective_clip, viewport) {
            ClipScissor::Culled => {
                // Boundary is fully clipped out; nothing to draw.
                return true;
            }
            ClipScissor::Unclipped => None,
            ClipScissor::Clipped(s) => Some(s),
        };
        // ADR-002 cache_hit path: bump bookkeeping, decide between
        // RasterCacheComposite emission (promoted boundary with snapshot)
        // and the per-segment BoundaryGeometry emission. Capture-job
        // enqueueing and emission deferred until after the entry borrow
        // ends so the cache and scratch lists are accessible mutably.
        let CacheHitDecision {
            handled,
            demote_snapshot,
            enqueue_capture,
            emit_composite_for,
        } = self.handle_cache_hit_bookkeeping(slice, body, cache_version);

        if demote_snapshot {
            self.boundary_raster_cache.remove(slice.boundary_id);
        }
        if let Some(job) = enqueue_capture {
            self.scratch_boundary_raster_capture_jobs.push(job);
        }
        if let Some(paint_bounds) = emit_composite_for
            && self.emit_raster_cache_composite(
                slice,
                paint_bounds,
                scale_factor,
                effective_clip,
                viewport,
                batches,
            )
        {
            return true;
        }

        if handled {
            // Wave 1 Phase 6 follow-up: when the slice was annotated
            // with a translate-only `replay_delta`, the cached vertex
            // bytes still encode the captured-frame world position.
            // Build a per-frame uniform override carrying the delta as
            // an `origin_offset` (in physical pixels) and tag each
            // BoundaryGeometry batch with its index so
            // `dispatch_boundary_geometry` binds the alternate uniform
            // group at draw time. The shader adds origin_offset to
            // every vertex position before NDC transform — the cached
            // captured-frame vertices land at the current world
            // position without re-tessellation.
            let uniform_override = slice.replay_delta.map(|delta| {
                let origin_offset_px = [delta.tx() * scale_factor, delta.ty() * scale_factor];
                self.get_or_create_boundary_uniform_override(origin_offset_px, viewport)
            });
            // Promoted-but-snapshot-missing falls through to the
            // BoundaryGeometry emission path below.
            if let Some(entry) = self.boundary_geometry_cache.get(&slice.boundary_id) {
                for segment in &entry.segments {
                    // audit C-020 regression: honor BOTH the
                    // snapshot-time segment scissor and this frame's
                    // effective clip. `.or()` kept the stored value
                    // and silently dropped the live clip whenever
                    // both were present; the wrapper-clip semantics
                    // promise their intersection, and an empty one
                    // means the segment is fully clipped out.
                    let scissor = match (segment.scissor, clip_scissor) {
                        (Some(stored), Some(current)) => match stored.intersect(current) {
                            Some(scissor) => Some(scissor),
                            None => continue,
                        },
                        (Some(stored), None) => Some(stored),
                        (None, current) => current,
                    };
                    batches.push(DrawBatch::BoundaryGeometry {
                        pipeline: segment.pipeline,
                        scissor,
                        is_opaque: segment.is_opaque,
                        first_index: (segment.index_slot.start / std::mem::size_of::<u32>()) as u32,
                        index_count: segment.index_count,
                        base_vertex: segment.base_vertex,
                        uniform_override,
                    });
                }
            }
            return true;
        }
        // Cache claimed a hit but our retained entry is stale
        // (version mismatch or missing); fall through to the
        // snapshot path to repopulate.

        // Snapshot path: capture pre-state, tessellate normally, then
        // mirror the produced vertex/index data into the boundary GPU
        // slot allocator so the next cache-hit frame can replay it.
        //
        // Phase C.1.2.5: the boundary's primitives are tessellated
        // through the legacy `tessellate_one_primitive` path, which
        // writes `depth = 0.0` placeholders on every emitted vertex
        // (it doesn't know about v2's per-primitive depth slots; that
        // patching happens in `emit_v2_batch`, which doesn't run for
        // boundary-slice content). Under v2 main pass's `GreaterEqual`
        // depth test those `depth = 0.0` fragments are rejected
        // behind any positive depth written by a pre-slice opaque
        // primitive — boundary content would silently disappear.
        // Set `tessellating_boundary_slice_no_depth = true` for the
        // duration of the tessellate loop so emitted Geometry batches
        // are tagged `no_depth = true` AND don't coalesce into
        // surrounding pre-slice batches (which would otherwise mix
        // depth-aware and depth-unaware vertices into the same draw
        // call). The dispatcher binds the depth-noop pipeline
        // variant for these batches (`Always` compare, no depth
        // write); painter's order is preserved by batch_sort's
        // BoundarySlice barrier (the slice's batches dispatch at the
        // correct submission-order position).
        let prev_no_depth_flag =
            std::mem::replace(&mut self.tessellating_boundary_slice_no_depth, true);
        let pre = SnapshotState {
            batch_len: batches.len(),
        };
        for primitive in body {
            self.tessellate_one_primitive(
                primitive,
                white_uv,
                scale_factor,
                effective_clip,
                viewport,
                vertices,
                rounded_rect_vertices,
                line_aa_vertices,
                path_aa_vertices,
                indices,
                batches,
                cache_version,
            );
        }
        self.tessellating_boundary_slice_no_depth = prev_no_depth_flag;
        if let Some(segments) = self.snapshot_boundary_to_gpu(
            &pre,
            vertices,
            rounded_rect_vertices,
            line_aa_vertices,
            path_aa_vertices,
            indices,
            batches,
        ) {
            // Free the previous cache entry's slots before overwriting
            // — otherwise the allocator considers them occupied
            // forever and the buffer leaks. Success may have involved
            // contents-preserving growth (audit E8), which keeps every
            // live slot at its unchanged offset, so the old entry's
            // offsets are still valid for `free_*` calls either way.
            if let Some(old_entry) = self.boundary_geometry_cache.remove(&slice.boundary_id) {
                for segment in &old_entry.segments {
                    self.boundary_buffers
                        .free_vertex(segment.pipeline, segment.vertex_slot);
                    self.boundary_buffers.free_index(segment.index_slot);
                }
            }
            // Snapshot path repopulates the cache — the boundary
            // changed (cache miss), so any previously-promoted raster
            // snapshot is now stale. Drop both the rebuilt cache
            // entry's counter and the matching raster snapshot.
            self.boundary_raster_cache.remove(slice.boundary_id);
            self.boundary_geometry_cache.insert(
                slice.boundary_id,
                BoundaryGeometryCache {
                    version: cache_version,
                    segments,
                    last_used_frame: self.frame_counter,
                    // ADR-002: a fresh snapshot resets the
                    // promotion counter. The boundary needs another
                    // `PROMOTION_THRESHOLD` consecutive cache-hit
                    // frames before re-promotion.
                    consecutive_cache_hits: 0,
                    raster_promoted: false,
                    // Text-aware fold (audit E10): the cached segments
                    // embed glyph vertices, so the future raster
                    // snapshot must be sized to include them.
                    paint_bounds: super::paint_bounds_of_primitives(
                        body,
                        Some(&self.text_measurer()),
                    ),
                },
            );
        }
        // Snapshot may fail only on true exhaustion — an allocation
        // failed even after contents-preserving growth, i.e. at
        // MAX_CAPACITY_BYTES (audit E8: growth itself no longer
        // invalidates anything). The boundary is still drawn correctly
        // this frame via the Geometry batches pushed by
        // `tessellate_one_primitive`. Next frame retries.
        true
    }

    /// Get-or-create a boundary uniform override encoding the given
    /// `origin_offset_px` (in *physical* pixels). Returns the index into
    /// `scratch_boundary_uniform_overrides` the matching
    /// [`DrawBatch::BoundaryGeometry`] batches should reference via
    /// their `uniform_override` field.
    ///
    /// The first call this frame with a given `origin_offset_px`
    /// allocates two small (16-byte) uniform buffers + two bind groups
    /// — one for the unified / rounded-rect / path-AA pipelines (which
    /// share the `Uniforms` layout) and one for the line-AA pipeline
    /// (which packs `origin_offset` into the unused `viewport_size.zw`
    /// lanes of `LineAAUniforms`). Subsequent calls with the same
    /// `origin_offset_px` reuse the existing entry (linear dedup,
    /// typically 1-2 entries per frame).
    pub(super) fn get_or_create_boundary_uniform_override(
        &mut self,
        origin_offset_px: [f32; 2],
        viewport: Size,
    ) -> u32 {
        use super::super::line_aa::LINE_AA_INV_LUT_RANGE_HALF;
        use super::super::types::{LineAAUniforms, Uniforms};

        if let Some(idx) = self
            .scratch_boundary_uniform_overrides
            .iter()
            .position(|o| o.origin_offset_px == origin_offset_px)
        {
            return u32::try_from(idx).expect("boundary uniform override index fits in u32");
        }

        let uniforms = Uniforms {
            viewport_size: [viewport.width, viewport.height],
            origin_offset: origin_offset_px,
        };
        let unified_bg = self.frame_arena_pool.alloc_uniform_bind_group(
            &self.queue,
            &self.uniform_bind_group_layout,
            Some("kui_boundary_uniform_override_unified_bg"),
            bytemuck::cast_slice(&[uniforms]),
        );

        let mut line_aa_uniforms =
            LineAAUniforms::new(viewport.width, viewport.height, LINE_AA_INV_LUT_RANGE_HALF);
        // LineAA packs origin_offset into the unused
        // `viewport_size.zw` lanes (see `boundary_raster_cache`'s
        // `build_capture_pass_uniform_bind_groups`).
        line_aa_uniforms.viewport_size[2] = origin_offset_px[0];
        line_aa_uniforms.viewport_size[3] = origin_offset_px[1];
        let line_aa_bg = self.frame_arena_pool.alloc_uniform_bind_group(
            &self.queue,
            &self.line_aa_uniform_bind_group_layout,
            Some("kui_boundary_uniform_override_line_aa_bg"),
            bytemuck::cast_slice(&[line_aa_uniforms]),
        );

        self.scratch_boundary_uniform_overrides
            .push(super::support::BoundaryUniformOverride {
                origin_offset_px,
                unified_bg,
                line_aa_bg,
            });
        u32::try_from(self.scratch_boundary_uniform_overrides.len() - 1)
            .expect("boundary uniform override count fits in u32")
    }

    /// Mirror the vertex / index data produced for this boundary slice
    /// (lying in the per-pipeline scratch Vecs at offsets past `pre`)
    /// into per-pipeline retained boundary GPU slots, so subsequent
    /// cache-hit frames can replay against the slot ranges without
    /// re-running CPU tessellation.
    ///
    /// Returns `None` only when the boundary buffers are exhausted —
    /// an allocation failed even after contents-preserving growth
    /// (audit E8: growth itself no longer invalidates anything). In
    /// that case the whole boundary cache is dropped to reclaim slot
    /// space and the boundary falls back to dynamic tessellation;
    /// re-snapshot happens on a later frame.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn snapshot_boundary_to_gpu(
        &mut self,
        pre: &SnapshotState,
        vertices: &[UnifiedVertex],
        rounded_rect_vertices: &[RoundedRectVertex],
        line_aa_vertices: &[LineAAVertex],
        path_aa_vertices: &[PathAAVertex],
        indices: &[u32],
        batches: &[DrawBatch],
    ) -> Option<Vec<CachedSegment>> {
        let mut segments = Vec::with_capacity(batches.len().saturating_sub(pre.batch_len));
        let mut allocations: Vec<(
            GeometryPipeline,
            boundary_buffers::VertexAllocation,
            boundary_buffers::IndexAllocation,
        )> = Vec::new();
        let vertex_buffers = BoundaryVertexBuffers {
            unified: vertices,
            rounded_rect: rounded_rect_vertices,
            line_aa: line_aa_vertices,
            path_aa: path_aa_vertices,
        };

        for batch in &batches[pre.batch_len..] {
            match self.try_snapshot_boundary_batch(batch, indices, &vertex_buffers) {
                BatchSnapshotResult::Skip => {}
                BatchSnapshotResult::Snapshot {
                    segment,
                    allocation,
                } => {
                    segments.push(segment);
                    allocations.push(allocation);
                }
                BatchSnapshotResult::Exhausted => {
                    self.clear_boundary_cache_on_exhaustion(&allocations);
                    return None;
                }
            }
        }

        Some(segments)
    }

    /// Tessellate one [`DrawBatch::Geometry`] into the boundary
    /// vertex / index buffers, returning [`BatchSnapshotResult::Skip`]
    /// for non-geometry batches or out-of-range indices,
    /// [`BatchSnapshotResult::Snapshot`] for the success path
    /// (including contents-preserving growth — audit E8), or
    /// [`BatchSnapshotResult::Exhausted`] when an allocation failed
    /// outright at `MAX_CAPACITY_BYTES`.
    fn try_snapshot_boundary_batch(
        &mut self,
        batch: &DrawBatch,
        indices: &[u32],
        vertices: &BoundaryVertexBuffers<'_>,
    ) -> BatchSnapshotResult {
        let DrawBatch::Geometry {
            pipeline,
            scissor,
            is_opaque,
            // The cached BoundaryGeometry replays bind a `no_depth`
            // variant via `fill_main_pass` rather than through
            // `DrawBatch::Geometry`'s field; here, we're capturing the
            // snapshot vertices into the GPU slot allocator. The
            // `no_depth` flag the snapshot-path Geometry batches arrived
            // with is already `true` (set by `try_handle_boundary_slice`
            // via `std::mem::replace` BEFORE the tessellate loop), but
            // the cache entry only needs `is_opaque` carried through —
            // future replays decide variant via `fill_main_pass`.
            no_depth: _,
            start_index,
            end_index,
        } = *batch
        else {
            return BatchSnapshotResult::Skip;
        };
        let start = start_index as usize;
        let end = end_index as usize;
        if end <= start || end > indices.len() {
            return BatchSnapshotResult::Skip;
        }
        let batch_indices = &indices[start..end];
        let Some((min_idx, max_idx)) = min_max_index(batch_indices) else {
            return BatchSnapshotResult::Skip;
        };
        let min_idx = min_idx as usize;
        let max_idx = max_idx as usize;
        let Some((vertex_bytes, stride)) = vertices.bytes_for(pipeline, min_idx, max_idx) else {
            return BatchSnapshotResult::Skip;
        };

        // Growth is contents-preserving (audit E8): a `grown`
        // allocation is as usable as any other — live slots and the
        // batches already emitted against them stay valid.
        let Some(vertex_alloc) = self.boundary_buffers.allocate_vertex(
            &self.device,
            &self.queue,
            pipeline,
            vertex_bytes.len(),
        ) else {
            return BatchSnapshotResult::Exhausted;
        };
        let index_bytes_len = std::mem::size_of_val(batch_indices);
        let Some(index_alloc) =
            self.boundary_buffers
                .allocate_index(&self.device, &self.queue, index_bytes_len)
        else {
            self.boundary_buffers
                .free_vertex(pipeline, vertex_alloc.range);
            return BatchSnapshotResult::Exhausted;
        };

        // Upload vertices to the slot.
        self.boundary_buffers
            .write_vertex(&self.queue, pipeline, vertex_alloc.range, vertex_bytes);

        // Build remapped index bytes: indices in the cached slot are
        // relative to the slot's vertex_base = 0; the draw call uses
        // base_vertex to reach the slot.
        let min_u32 = u32::try_from(min_idx).unwrap_or(u32::MAX);
        let remapped: Vec<u32> = batch_indices.iter().map(|i| i - min_u32).collect();
        let remapped_bytes: &[u8] = bytemuck::cast_slice(&remapped);
        self.boundary_buffers
            .write_index(&self.queue, index_alloc.range, remapped_bytes);

        let base_vertex = i32::try_from(vertex_alloc.range.start / stride).unwrap_or(0);
        BatchSnapshotResult::Snapshot {
            segment: CachedSegment {
                pipeline,
                scissor,
                is_opaque,
                vertex_slot: vertex_alloc.range,
                index_slot: index_alloc.range,
                index_count: batch_indices.len() as u32,
                base_vertex,
            },
            allocation: (pipeline, vertex_alloc, index_alloc),
        }
    }

    /// Drop the entire boundary cache after slot-space exhaustion
    /// (an allocation failed even after contents-preserving growth
    /// hit `MAX_CAPACITY_BYTES`). No buffer was replaced and no slot
    /// was invalidated — already-emitted draws this frame remain
    /// correct; the clear is purely to reclaim slot space so later
    /// frames can re-allocate. Boundaries resnapshot next frame.
    ///
    /// Known imperfection (pre-existing): a boundary snapshotted
    /// *later this same frame* can be handed a just-cleared range and
    /// overwrite bytes an earlier-emitted batch still references —
    /// bounded to the rare frame that exhausts `MAX_CAPACITY_BYTES`.
    /// Deferring the clear to frame end would close it; revisit if the
    /// exhaustion warn ever fires in practice.
    fn clear_boundary_cache_on_exhaustion(
        &mut self,
        _staged_allocations: &[(
            GeometryPipeline,
            boundary_buffers::VertexAllocation,
            boundary_buffers::IndexAllocation,
        )],
    ) {
        tracing::warn!(
            "kui boundary buffers exhausted at max capacity; dropping all cache \
             entries to reclaim slot space (existing slots stayed valid this \
             frame). consider raising MAX_CAPACITY_BYTES if this fires often."
        );
        self.boundary_geometry_cache.clear();
        self.boundary_buffers.clear_all();
        // Allocator ranges were returned to the free list; buffers and
        // their contents are untouched.
    }
}

/// Intersect two physical-pixel clip rects in the `[left, top, right,
/// bottom]` encoding the tessellators use, honoring the
/// [`UnifiedVertex::NO_CLIP`](super::super::types::UnifiedVertex::NO_CLIP)
/// sentinel (`bottom < 0.0` = unclipped) on either side. A degenerate
/// (empty) result is intentionally representable — `ScissorRect::
/// from_clip` maps it to `ClipScissor::Culled` and the slice draws
/// nothing (audit C-020).
fn intersect_clip_rects(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    if a[3] < 0.0 {
        return b;
    }
    if b[3] < 0.0 {
        return a;
    }
    [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ]
}

/// Borrowed view over the per-pipeline tessellation vertex buffers a
/// boundary snapshot may need to slice from. Bundled to keep
/// [`UnifiedRenderer::try_snapshot_boundary_batch`]'s arg count under
/// the clippy `too_many_arguments` cap.
struct BoundaryVertexBuffers<'a> {
    unified: &'a [UnifiedVertex],
    rounded_rect: &'a [RoundedRectVertex],
    line_aa: &'a [LineAAVertex],
    path_aa: &'a [PathAAVertex],
}

impl BoundaryVertexBuffers<'_> {
    /// Slice the right per-pipeline buffer to `min..=max`, returning
    /// the raw bytes and the per-vertex stride. Returns `None` if
    /// `max` is past the end of the selected buffer (caller should
    /// skip the batch).
    fn bytes_for(
        &self,
        pipeline: GeometryPipeline,
        min_idx: usize,
        max_idx: usize,
    ) -> Option<(&[u8], usize)> {
        match pipeline {
            GeometryPipeline::Unified => (max_idx < self.unified.len()).then(|| {
                (
                    bytemuck::cast_slice(&self.unified[min_idx..=max_idx]),
                    std::mem::size_of::<UnifiedVertex>(),
                )
            }),
            GeometryPipeline::RoundedRect => (max_idx < self.rounded_rect.len()).then(|| {
                (
                    bytemuck::cast_slice(&self.rounded_rect[min_idx..=max_idx]),
                    std::mem::size_of::<RoundedRectVertex>(),
                )
            }),
            GeometryPipeline::LineAA => (max_idx < self.line_aa.len()).then(|| {
                (
                    bytemuck::cast_slice(&self.line_aa[min_idx..=max_idx]),
                    std::mem::size_of::<LineAAVertex>(),
                )
            }),
            GeometryPipeline::PathAA => (max_idx < self.path_aa.len()).then(|| {
                (
                    bytemuck::cast_slice(&self.path_aa[min_idx..=max_idx]),
                    std::mem::size_of::<PathAAVertex>(),
                )
            }),
        }
    }
}

/// Outcome of the cache-hit bookkeeping pass.
///
/// Returned by [`UnifiedRenderer::handle_cache_hit_bookkeeping`] so
/// the caller can act on the decisions *after* the mutable borrow of
/// `boundary_geometry_cache` ends — letting it acquire other `&mut self`
/// borrows (e.g. `boundary_raster_cache.remove(...)`,
/// `scratch_boundary_raster_capture_jobs.push(...)`).
pub(super) struct CacheHitDecision {
    /// Entry was found and the version matched (i.e. the cache hit).
    handled: bool,
    /// The boundary's `paint_bounds` changed under cache_hit — defensively
    /// drop any snapshot it had.
    demote_snapshot: bool,
    /// Boundary just reached `PROMOTION_THRESHOLD` consecutive cache
    /// hits. Capture job to enqueue.
    enqueue_capture: Option<super::boundary_raster_cache::RasterCaptureJob>,
    /// Boundary is already promoted AND the snapshot is present in
    /// `boundary_raster_cache`. Emit a composite for `paint_bounds`.
    emit_composite_for: Option<crate::layout::Rect>,
}

/// Apply an observed `paint_bounds` change to a `BoundaryGeometryCache`
/// entry and return whether the matching snapshot should be demoted.
///
/// Phase 4 (ADR-002, C1 Phase 4) distinguishes two kinds of paint_bounds
/// drift:
///
/// - **Translate-only** (`old.size == new.size`, just shifted origin):
///   under Phase 3 the cached primitive stream's bounds shift by the
///   delta between captured and current outer transform. The boundary's
///   *local* geometry is unchanged, so the snapshot's texture content
///   remains valid. Refresh `entry.paint_bounds` to `new` so the
///   composite-side dispatch lands the textured quad at the current
///   world position; keep `raster_promoted` and `consecutive_cache_hits`
///   untouched. Returns `false`.
///
/// - **Real shape change** (`old.size != new.size`): the boundary's
///   local geometry changed (size grew/shrank, or rotation produced a
///   different AABB). The snapshot's texture is stale. Reset the
///   promotion counter, clear `raster_promoted`, and signal demotion.
///   Returns `true` iff a snapshot was previously promoted.
///
/// Returns `false` when `entry.paint_bounds == None` (first observation
/// of this boundary; no drift to compare against).
#[cfg(test)]
pub(super) fn apply_paint_bounds_drift_for_test(
    entry: &mut super::boundary_cache::BoundaryGeometryCache,
    new_bounds: crate::layout::Rect,
) -> bool {
    apply_paint_bounds_drift(entry, new_bounds)
}

fn apply_paint_bounds_drift(
    entry: &mut super::boundary_cache::BoundaryGeometryCache,
    new_bounds: crate::layout::Rect,
) -> bool {
    let Some(old) = entry.paint_bounds else {
        entry.paint_bounds = Some(new_bounds);
        return false;
    };
    if old == new_bounds {
        return false;
    }
    if old.size == new_bounds.size {
        entry.paint_bounds = Some(new_bounds);
        return false;
    }
    let was_promoted = entry.raster_promoted;
    entry.raster_promoted = false;
    entry.consecutive_cache_hits = 0;
    entry.paint_bounds = Some(new_bounds);
    was_promoted
}

impl super::UnifiedRenderer {
    /// Run the bookkeeping side of the cache-hit path:
    /// - bump `consecutive_cache_hits` (saturating);
    /// - refresh observed paint_bounds;
    /// - decide whether to demote / enqueue capture / emit composite.
    ///
    /// Returns a [`CacheHitDecision`] the caller acts on after the
    /// `&mut self.boundary_geometry_cache` borrow ends.
    /// `body` is the slice's resolved primitive body: for root-level
    /// slices, `primitives[slice.start..slice.end]`; for clip-preserved
    /// slices (audit C-020), the innermost wrapper group's children as
    /// unwrapped by [`Self::try_handle_boundary_slice`].
    pub(super) fn handle_cache_hit_bookkeeping(
        &mut self,
        slice: &crate::render::BoundarySlice,
        body: &[crate::render::Primitive],
        cache_version: super::boundary_cache::CacheVersion,
    ) -> CacheHitDecision {
        let mut decision = CacheHitDecision {
            handled: false,
            demote_snapshot: false,
            enqueue_capture: None,
            emit_composite_for: None,
        };

        let snapshot_present = self.boundary_raster_cache.contains(slice.boundary_id);
        // Built before the `&mut` cache-entry borrow below (the
        // measurer only clones the shared TextSystem Arc).
        let text_measurer = self.text_measurer();

        let Some(entry) = self.boundary_geometry_cache.get_mut(&slice.boundary_id) else {
            return decision;
        };
        if entry.version != cache_version {
            return decision;
        }
        decision.handled = true;
        entry.last_used_frame = self.frame_counter;
        entry.consecutive_cache_hits = entry
            .consecutive_cache_hits
            .saturating_add(1)
            .min(crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD);

        // Wave 1 Phase 6: when the producer pushed primitives unchanged
        // and annotated the slice with a translate-only `replay_delta`,
        // the cached primitives encode the *captured-frame* world coords.
        // Shift the observed bounds by the delta so paint_bounds drift
        // detection sees the current-frame bounds and updates `paint_bounds`
        // — which becomes the composite quad's `dest_rect` and lands the
        // snapshot at the current world position.
        // Same text-aware fold as the snapshot site (audit E10) — a
        // text-blind observation here would permanently disagree with
        // the cached text-aware paint_bounds and demote the snapshot
        // every frame.
        let observed_bounds =
            super::paint_bounds_of_primitives(body, Some(&text_measurer)).map(|b| {
                match slice.replay_delta {
                    Some(delta) => b.translate(delta.tx(), delta.ty()),
                    None => b,
                }
            });
        if let Some(new_bounds) = observed_bounds
            && apply_paint_bounds_drift(entry, new_bounds)
        {
            decision.demote_snapshot = true;
        }

        if entry.raster_promoted && snapshot_present {
            decision.emit_composite_for = entry.paint_bounds;
        } else if entry.consecutive_cache_hits
            == crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD
            && !entry.raster_promoted
            && let Some(paint_bounds) = entry.paint_bounds
        {
            decision.enqueue_capture = Some(super::boundary_raster_cache::RasterCaptureJob {
                boundary_id: slice.boundary_id,
                segments: entry.segments.clone(),
                paint_bounds,
                scale_factor: f32::from_bits(cache_version.scale_factor_bits),
            });
        }

        decision
    }

    /// Push a `DrawBatch::RasterCacheComposite` for a promoted
    /// boundary whose snapshot is present in `boundary_raster_cache`.
    /// Returns `true` if the composite was emitted, `false` if the
    /// snapshot was unexpectedly missing (caller should fall back to
    /// the per-segment emission).
    pub(super) fn emit_raster_cache_composite(
        &mut self,
        slice: &crate::render::BoundarySlice,
        paint_bounds: crate::layout::Rect,
        scale_factor: f32,
        clip_rect: [f32; 4],
        viewport: crate::layout::Size,
        batches: &mut Vec<DrawBatch>,
    ) -> bool {
        use super::super::types::StaticGraphicUniforms;

        // touch() returns an Option<&Snapshot>, so capture the fields
        // we need before the &mut self call below borrows the pool.
        let snapshot_info = {
            let Some(snapshot) = self
                .boundary_raster_cache
                .touch(slice.boundary_id, self.frame_counter)
            else {
                return false;
            };
            (
                std::sync::Arc::clone(&snapshot.handles.bind_group),
                snapshot.used_size,
                snapshot.snapshot_size,
            )
        };
        let (texture_bind_group, used_size, snapshot_size) = snapshot_info;

        let dest_rect_px = [
            paint_bounds.left() * scale_factor,
            paint_bounds.top() * scale_factor,
            paint_bounds.right() * scale_factor,
            paint_bounds.bottom() * scale_factor,
        ];

        // Pre-build the per-frame composite uniform bind group (was
        // built inline in `dispatch_raster_cache_composite`; moved
        // here so the dispatch path keeps the `&self` borrow needed
        // for `fill_main_pass`).
        let viewport_w = viewport.width.max(1.0);
        let viewport_h = viewport.height.max(1.0);
        let dest_min_ndc = [
            super::pixel_x_to_ndc(dest_rect_px[0], viewport_w),
            super::pixel_y_to_ndc(dest_rect_px[1], viewport_h),
        ];
        let dest_max_ndc = [
            super::pixel_x_to_ndc(dest_rect_px[2], viewport_w),
            super::pixel_y_to_ndc(dest_rect_px[3], viewport_h),
        ];
        let uv_max = [
            used_size.0 as f32 / snapshot_size.0 as f32,
            used_size.1 as f32 / snapshot_size.1 as f32,
        ];
        let composite_uniforms = StaticGraphicUniforms {
            dest_rect_ndc: [
                dest_min_ndc[0],
                dest_min_ndc[1],
                dest_max_ndc[0],
                dest_max_ndc[1],
            ],
            uv_rect: [0.0, 0.0, uv_max[0], uv_max[1]],
            opacity: [1.0, 0.0, 0.0, 0.0],
            tint: [0.0, 0.0, 0.0, 0.0],
            // Placeholder, not a batch_sort depth slot. The dispatcher
            // binds the DepthNoop static-graphic variant for raster
            // composites (audit D5: `Always` compare, no depth write),
            // so this value never participates in a depth test —
            // painter's-order dispatch position carries visibility,
            // exactly like the boundary-slice geometry replays.
            depth: 0.0,
            _padding: [0.0; 3],
        };
        let uniform_bind_group = self.frame_arena_pool.alloc_uniform_bind_group(
            &self.queue,
            &self.static_graphic_uniform_bind_group_layout,
            Some("kui_boundary_raster_composite_uniform_bg"),
            bytemuck::cast_slice(&[composite_uniforms]),
        );

        let job = super::boundary_raster_cache::RasterComposeJob {
            texture_bind_group,
            uniform_bind_group,
        };
        let job_index = self.scratch_boundary_raster_composite_jobs.len();
        self.scratch_boundary_raster_composite_jobs.push(job);
        super::support::DrawBatch::push_raster_cache_composite(
            batches,
            clip_rect,
            viewport,
            job_index,
            dest_rect_px,
        );
        true
    }
}

/// Per-batch outcome from `try_snapshot_boundary_batch`: either the
/// caller should skip and continue, accept a snapshotted segment plus
/// its allocation record, or abort the whole snapshot and clear the
/// cache because the boundary buffers are exhausted (allocation
/// failed outright at max capacity — growth itself is
/// contents-preserving and flows through `Snapshot`, audit E8).
enum BatchSnapshotResult {
    Skip,
    Snapshot {
        segment: CachedSegment,
        allocation: (
            GeometryPipeline,
            boundary_buffers::VertexAllocation,
            boundary_buffers::IndexAllocation,
        ),
    },
    Exhausted,
}
