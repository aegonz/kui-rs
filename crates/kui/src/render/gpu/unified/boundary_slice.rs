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

use super::boundary_buffers::{BlockAllocation, PopulationCopy};
use super::boundary_cache::{
    BoundaryGeometryCache, CacheVersion, CachedSegment, SnapshotState, slice_is_cacheable,
};
#[cfg(test)]
use super::population_gate::Work;
use super::population_gate::{Population, Upload};
use super::support::{ClipScissor, DrawBatch, GeometryPipeline, ScissorRect, physical_clip};
use super::{UnifiedRenderer, min_max_index};

impl UnifiedRenderer {
    /// Try to replay a cached tessellation for `slice`, or snapshot the
    /// new tessellation into the cache, depending on the slice's
    /// `cache_hit` flag and whether a matching cache entry exists: one of
    /// the frame's cache version that was populated from the slice's
    /// capture, under an ancestor clip that covers the slice's. An entry
    /// of another capture is dropped, never replayed (PF-1), and so is one
    /// populated under a clip that hid part of what the slice shows now
    /// (PF-17).
    ///
    /// A slice preserved under a clip (audit C-020) covers exactly one
    /// clip-only `Group` wrapper; it is unwrapped first, so
    /// cacheability is judged on the wrapper's children with the
    /// wrapper's clip as the scissor. A slice that carries a
    /// `replay_delta` is not unwrapped: there a lone clip group is
    /// content that drifted with the boundary (PF-8).
    ///
    /// Returns `true` when the slice was handled here; the caller
    /// advances past it. A cache-hit slice with a cacheable body always
    /// is: it is replayed from its retained geometry, or tessellated
    /// here, which draws it this frame (an empty body draws nothing).
    /// Returns `false` when the caller must draw the slice uncached
    /// through the standard per-primitive path:
    ///
    /// - the slice's body is not cacheable (it holds a group, a static
    ///   graphic, a shader or a backdrop blur, or it is one clip group
    ///   that has drifted);
    /// - the slice is not a cache hit (first frame, or animated content).
    ///
    /// A slice tessellated here populates the cache when uploading its
    /// geometry fits what is left of the frame's render budget (V1-D18).
    /// The decision follows the tessellation, which says exactly what
    /// the upload holds, and costs only the upload: the slice is drawn
    /// either way (PF-12). A population that does not fit is deferred,
    /// never forced: a later frame with slack populates the slice, and
    /// until then every frame tessellates it again. Nor does a frame
    /// populate anything once it has found the boundary buffers
    /// exhausted ([`Self::clear_boundary_cache_on_exhaustion`]).
    ///
    /// A population takes its blocks and queues the copies that fill
    /// them; the bytes arrive when the frame's encoder runs
    /// ([`Self::encode_population_copies`]). Until that encoder holds the
    /// copies the entry is not replayed: a second slice of the boundary
    /// in the same frame is tessellated here like the first, and
    /// populates nothing.
    ///
    /// Every path that draws a slice applies its translate-only
    /// `replay_delta`, because a cache-hit slice's primitives sit where
    /// the boundary was captured: the replay, the tessellation here
    /// (populated or deferred), and the caller's uncached draw.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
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
        //
        // PF-8: only a slice at rest is unwrapped. Under a `replay_delta`
        // a lone clip group is not a wrapper: `RepaintBoundary` sends a
        // delta for a root-level boundary only, so the group is the
        // boundary's own content (everything it drew sits inside one
        // `with_clip`), captured where the boundary was and drifted with
        // it. Unwrapped, its clip became a scissor at the captured
        // position while the delta moved the geometry out from under it:
        // the boundary painted nothing once it had moved by its own
        // width. Left wrapped, the body holds a group, so the caller
        // draws it uncached with each primitive moved by the delta, and
        // the clip moves with the content it cuts.
        let mut body: &[Primitive] = &primitives[slice.start..slice.end];
        let mut effective_clip = clip_rect;
        if slice.replay_delta.is_none() {
            while let [Primitive::Group(group)] = body {
                if group.effect.is_some() {
                    break;
                }
                let Some(clip) = group.clip else { break };
                // `physical_clip`: a wrapper clip that ends above the
                // surface stays a clip. Read as "no clip", it drew the
                // body in full and was stored as the clip of a population
                // that covers everything (PF-17).
                effective_clip =
                    intersect_clip_rects(effective_clip, physical_clip(clip, scale_factor));
                body = &group.primitives;
            }
        }

        if !slice_is_cacheable(body, 0, body.len()) {
            return false;
        }

        // Phase 4 only engages when the caller flags `cache_hit=true`,
        // signalling that the slice is expected to be byte-identical
        // to the previous frame's emission. When `cache_hit=false`
        // the boundary's primitives are animated (or first-frame), in
        // which case retaining them every frame is pure tax: the blocks
        // and the copies into them never amortize. Returning `false`
        // lets the outer tessellation loop drive the primitives through
        // the dynamic vertex buffer at no cache cost.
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
                self.keep_entry_of_culled_slice(slice);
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
            stale_entry,
            copies_pending,
            demote_snapshot,
            enqueue_capture,
            emit_composite_at,
        } = self.handle_cache_hit_bookkeeping(slice, body, effective_clip, cache_version);

        if stale_entry {
            // The entry does not hold what this slice shows.
            //
            // PF-1: it was populated from another capture of this
            // boundary. The slice is a cache hit against a frame this
            // renderer never rendered: one displaced in the mailbox, one
            // the compositor skipped, or one in which the boundary
            // re-captured without recording a slice.
            //
            // PF-17: it was populated from this capture, under an ancestor
            // clip that did not cover the slice's. The slice it was made
            // from was cut to that clip when it was recorded, so the entry
            // lacks the primitives the wider clip has brought into view,
            // and its segments are scissored to the old clip.
            //
            // Either way the geometry, and the raster snapshot made from
            // it, are not this slice's. Drop both now, whether or not this
            // frame has the budget to populate again: a deferred slice is
            // drawn uncached from its own primitives, never from the stale
            // entry. An earlier slice of this frame may have replayed the
            // entry: its batches draw from the blocks until the frame is
            // submitted, so the blocks are kept that long.
            self.drop_boundary_entry_mid_frame(slice.boundary_id);
        }
        if demote_snapshot {
            self.boundary_raster_cache.remove(slice.boundary_id);
        }
        if let Some(job) = enqueue_capture {
            self.scratch_boundary_raster_capture_jobs.push(job);
        }
        if let Some(origin_px) = emit_composite_at
            && self.emit_raster_cache_composite(slice, origin_px, effective_clip, viewport, batches)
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
            let uniform_override = slice
                .replay_delta
                .map(|delta| self.boundary_replay_uniform_override(delta, scale_factor, viewport));
            // A promoted boundary whose snapshot is missing, or one that
            // stands between pixels of where its snapshot was captured,
            // is drawn from its retained geometry like any other hit.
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
                        first_index: segment.first_index,
                        index_count: segment.index_count,
                        base_vertex: segment.base_vertex,
                        uniform_override,
                    });
                }
            }
            return true;
        }
        // The producer reports a hit, but there is no entry to replay:
        // none yet, one of another cache version, one of another capture
        // or of a narrower clip (dropped above), or one this frame
        // populated, whose blocks hold nothing before the frame's encoder
        // runs. Fall through to tessellate, and to populate unless the
        // entry is there already.

        // PF-12: a body with nothing in it (a wrapper clip around no
        // content) has nothing to retain and nothing to draw, so it is
        // not a population. Admitted, it left an entry with no geometry
        // and taught the gate the cost of the bare call.
        if body.is_empty() {
            return true;
        }

        // Tessellate the slice. That draws it this frame, whether its
        // geometry is then retained or not, and it is what a population
        // uploads: the slice's vertex / index data is mirrored into
        // blocks of the boundary GPU buffers so the next cache-hit frame
        // can replay it.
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
        //
        // The bytes sit where the boundary was captured, so a slice
        // that has drifted since (a population deferred for some
        // frames lands on a later one, or never) is drawn under the
        // replay's `origin_offset` uniform. The override only
        // positions this frame's draw: retained bytes stay at the
        // captured position, which every later replay offsets from.
        let prev_no_depth_flag =
            std::mem::replace(&mut self.tessellating_boundary_slice_no_depth, true);
        let uniform_override = slice
            .replay_delta
            .map(|delta| self.boundary_replay_uniform_override(delta, scale_factor, viewport));
        let prev_uniform_override = std::mem::replace(
            &mut self.tessellating_boundary_slice_uniform_override,
            uniform_override,
        );
        let pre = SnapshotState {
            batch_len: batches.len(),
            index_len: indices.len(),
            vertex_counts: vertex_counts(
                vertices,
                rounded_rect_vertices,
                line_aa_vertices,
                path_aa_vertices,
            ),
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
        self.tessellating_boundary_slice_uniform_override = prev_uniform_override;
        // The tessellation ends here. A test that has stopped the gate's
        // clock moves it on at this point, so a clock read above this line
        // has not seen the tessellation (PF-20).
        #[cfg(test)]
        self.population_gate.worked(Work::Tessellation);

        // A frame that found the boundary buffers exhausted retains
        // nothing more: the blocks a population would be given are the
        // ones its earlier batches still draw from
        // ([`Self::clear_boundary_cache_on_exhaustion`]). The batches
        // above have drawn the slice, and the next frame populates it.
        //
        // Nor is a boundary populated twice in a frame. An earlier slice
        // of this frame retained this capture, under a clip that covers
        // this one's, and its copies are queued: the batches above have
        // drawn this slice, and the next frame replays the entry for
        // both.
        if self.boundary_populations_closed || copies_pending {
            return true;
        }

        // MR-07 (V1-D18): retaining the geometry costs the frame time, and
        // the tessellation says exactly what is retained. When that would
        // push this frame past its render budget, the slice stays
        // uncached: the batches above have drawn it, and a later frame
        // with slack populates it. A population that never fits is never
        // forced (ADR-046:368). The frame's clock is read after the
        // tessellation, so that is charged to the frame, not to the
        // population: the frame spends it either way (PF-12).
        let upload = upload_of_slice(
            &pre,
            vertex_bytes(
                vertices,
                rounded_rect_vertices,
                line_aa_vertices,
                path_aa_vertices,
            ),
            indices,
            batches,
        );
        let gated_at = self.population_gate.now();
        let elapsed = self.population_gate.elapsed(gated_at);
        if self.population_gate.admit(upload, elapsed) == Population::Defer {
            return true;
        }

        // Whatever is still retained for this boundary goes first: an
        // entry of another cache version, which was neither replayed nor
        // found stale above. Its blocks and its segment list are there
        // for the population that replaces it, and the raster snapshot
        // made from it is stale either way: the boundary is populated
        // again, or the exhaustion below drops every snapshot. Nothing in
        // this frame draws from that entry: an entry is replayed only
        // under the frame's own cache version.
        self.drop_boundary_entry_mid_frame(slice.boundary_id);
        #[cfg(test)]
        self.population_gate.worked(Work::Release);
        // What the gate learns from starts here: giving the slice batches
        // of its own, taking its blocks and listing its segments. The
        // drop above is no part of it, and the fold of the paint bounds
        // below is not either: neither is what retaining these segments
        // costs. The copies that fill the blocks are timed where they
        // are recorded ([`Self::encode_population_copies`]).
        let prepare_started = self.population_gate.now();
        #[cfg(test)]
        self.population_gate.worked(Work::Split);
        split_batch_at_slice_start(batches, &pre);
        if let Some((allocation, segments)) = self.snapshot_boundary_to_gpu(
            &pre,
            vertices,
            rounded_rect_vertices,
            line_aa_vertices,
            path_aa_vertices,
            indices,
            batches,
        ) {
            #[cfg(test)]
            self.population_gate.worked(Work::Preparation);
            // Only a population that fitted the boundary buffers as they
            // were is a sample of what one costs. One a buffer had to grow
            // for also paid for the new buffer and the copy of the old one
            // into it, which the next population of its size does not: the
            // clock is not read for it again.
            let sample = (!allocation.grown).then(|| {
                let prepared = self
                    .population_gate
                    .now()
                    .saturating_duration_since(prepare_started);
                (upload, prepared)
            });
            debug_assert_eq!(
                (upload.segments, upload.bytes),
                (segments.len(), allocation.blocks.bytes()),
                "the gate was asked about exactly what the population retains (PF-12)"
            );
            // Text-aware fold (audit E10): the cached segments embed
            // glyph vertices, so the future raster snapshot must be sized
            // to include them. These are the bounds where the body's
            // primitives sit; a slice populated while it drifts is moved
            // by its next hit.
            let captured_paint_bounds =
                super::paint_bounds_of_primitives(body, Some(&self.text_measurer()));
            #[cfg(test)]
            self.population_gate.worked(Work::PaintBounds);
            self.boundary_geometry_cache.insert(
                slice.boundary_id,
                BoundaryGeometryCache {
                    version: cache_version,
                    capture_id: slice.capture_id,
                    // What the body above was cut to when it was recorded,
                    // and what the tessellation above scissored every
                    // segment to (PF-17).
                    populated_clip: effective_clip,
                    blocks: allocation.blocks,
                    copies_pending: true,
                    segments,
                    last_used_frame: self.frame_counter,
                    // ADR-002: a fresh snapshot resets the
                    // promotion counter. The boundary needs another
                    // `PROMOTION_THRESHOLD` consecutive cache-hit
                    // frames before re-promotion.
                    consecutive_cache_hits: 0,
                    raster_promoted: false,
                    too_large_for_a_snapshot: false,
                    paint_bounds: captured_paint_bounds,
                    captured_paint_bounds,
                },
            );
            // The slice's bytes are in the frame's own buffers once those
            // are written, from where the slice began in each. The frame
            // copies them into the blocks then, ahead of everything that
            // draws.
            self.scratch_population_copies.push(PopulationCopy {
                boundary_id: slice.boundary_id,
                blocks: allocation.blocks,
                vertex_source: pre.vertex_byte_offsets(),
                index_source: pre.index_len * std::mem::size_of::<u32>(),
                sample,
            });
            #[cfg(test)]
            {
                self.boundary_populations += 1;
            }
        }
        // Snapshot may fail only on true exhaustion — an allocation
        // failed even after contents-preserving growth, i.e. at
        // MAX_CAPACITY_BYTES (audit E8: growth itself no longer
        // invalidates anything). Nothing was queued then. The boundary
        // is still drawn correctly this frame via the Geometry batches
        // pushed by `tessellate_one_primitive`. Next frame retries.
        true
    }

    /// Note that the entry a cache-hit slice would replay is in use this
    /// frame, although the slice's clip leaves none of it on the surface
    /// and nothing of it is drawn.
    ///
    /// [`Self::finalize_frame`] drops every entry no slice of the frame
    /// used, and the raster snapshot with it: that is how the geometry of a
    /// boundary that left the frame is released. A boundary whose clip
    /// left the surface is still in the frame, of the same capture, and
    /// what it retained is as good as it was. Dropped, it was populated
    /// again by the frame that brought the clip back, and promoted again
    /// three hits later.
    ///
    /// Only the entry the slice would replay is kept: the one of its
    /// capture. (Every entry is of the frame's cache version: a drift of
    /// that drops them all before the frame tessellates anything.) Whether
    /// its population covers the clip is left to the hit that draws
    /// something. Nothing else of it changes: a frame that shows nothing
    /// of the boundary is neither a hit towards its promotion nor a reason
    /// to start over.
    fn keep_entry_of_culled_slice(&mut self, slice: &BoundarySlice) {
        if let Some(entry) = self.boundary_geometry_cache.get_mut(&slice.boundary_id)
            && entry.capture_id == slice.capture_id
        {
            entry.last_used_frame = self.frame_counter;
        }
    }

    /// The uniform override that draws a drifted slice's captured-frame
    /// bytes at the boundary's current position: `replay_delta`'s
    /// translation as an `origin_offset` in physical pixels.
    ///
    /// Shared by every draw of a drifted slice from those bytes: the
    /// replay of retained geometry, the frame that populates it, and the
    /// uncached draw of a deferred population.
    pub(super) fn boundary_replay_uniform_override(
        &mut self,
        replay_delta: crate::layout::Transform2D,
        scale_factor: f32,
        viewport: Size,
    ) -> u32 {
        let origin_offset_px = [
            replay_delta.tx() * scale_factor,
            replay_delta.ty() * scale_factor,
        ];
        self.get_or_create_boundary_uniform_override(origin_offset_px, viewport)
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

    /// Retain the geometry a boundary slice appended to the frame (what
    /// lies in the per-pipeline scratch Vecs and in `indices` past `pre`)
    /// in blocks of the boundary GPU buffers, so subsequent cache-hit
    /// frames can replay it without re-running CPU tessellation.
    ///
    /// The blocks are as long as what the tessellation left: one for the
    /// tail of each pipeline's vertices in that pipeline's buffer, one
    /// for the slice's indices in the index buffer. So a population takes
    /// five slots at the most, however many segments it draws with, and
    /// none for a pipeline the slice appended nothing to. Each of the
    /// slice's batches becomes a segment that draws its run of the index
    /// block with its pipeline's base vertex
    /// ([`BoundaryBlocks::base_vertex`](super::boundary_buffers::BoundaryBlocks::base_vertex)).
    ///
    /// No byte is moved here. The caller queues the copies that fill the
    /// blocks from the frame's own buffers
    /// ([`PopulationCopy`]), and the segments draw nothing before those
    /// have run.
    ///
    /// Returns the blocks, which the entry owns from here on, with
    /// whether a buffer had to grow for them, and the segments, in a list
    /// of an entry dropped before when one is kept.
    ///
    /// Returns `None` only when the boundary buffers are exhausted —
    /// an allocation failed even after contents-preserving growth
    /// (audit E8: growth itself no longer invalidates anything). The
    /// blocks taken before the one that failed are back with their
    /// allocators. In that case the whole boundary cache is dropped to
    /// reclaim slot space and the boundary falls back to dynamic
    /// tessellation; re-snapshot happens on a later frame.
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
    ) -> Option<(BlockAllocation, Vec<CachedSegment>)> {
        let vertex_tails = vertex_tails(
            pre,
            vertices,
            rounded_rect_vertices,
            line_aa_vertices,
            path_aa_vertices,
        );
        let index_tail: &[u8] = bytemuck::cast_slice(&indices[pre.index_len..]);
        let Some(allocation) = self.boundary_buffers.allocate_blocks(
            &self.device,
            &self.queue,
            vertex_tails.map(<[u8]>::len),
            index_tail.len(),
        ) else {
            self.clear_boundary_cache_on_exhaustion();
            return None;
        };
        let blocks = allocation.blocks;

        let slice_batches = &batches[pre.batch_len..];
        let mut segments = self.boundary_segment_lists.take(slice_batches.len());
        let base_vertices = GeometryPipeline::ALL
            .map(|pipeline| blocks.base_vertex(pipeline, pre.vertex_counts[pipeline.slot()]));
        // The slice's first index sits at the start of the index block.
        let block_first_index = blocks.first_index();
        let slice_first_index = pre.index_len as u32;
        for batch in slice_batches {
            let DrawBatch::Geometry {
                pipeline,
                scissor,
                is_opaque,
                // The cached BoundaryGeometry replays bind a `no_depth`
                // variant via `fill_main_pass` rather than through
                // `DrawBatch::Geometry`'s field. The `no_depth` flag the
                // snapshot-path Geometry batches arrived with is already
                // `true` (set by `try_handle_boundary_slice` via
                // `std::mem::replace` BEFORE the tessellate loop), but
                // the cache entry only needs `is_opaque` carried through —
                // future replays decide variant via `fill_main_pass`.
                no_depth: _,
                // The override positions this frame's draw of a drifted
                // slice. The retained bytes stay at the captured position,
                // and each replay binds the override for its own delta.
                uniform_override: _,
                start_index,
                end_index,
            } = *batch
            else {
                // Only plain geometry is retained (`slice_is_cacheable`:
                // rects, circles, lines, paths, shadows, text, images),
                // and each of those reaches the batch list through
                // `DrawBatch::push_with_depth_mode` alone. A batch of
                // another kind is a draw the replay cannot make.
                debug_assert!(
                    false,
                    "a cacheable body tessellates to geometry batches only: {batch:?}"
                );
                continue;
            };
            debug_assert!(
                slice_first_index <= start_index
                    && start_index < end_index
                    && end_index as usize <= indices.len(),
                "a slice's batch draws a run of the slice's own indices: {batch:?}"
            );
            debug_assert!(
                segment_indices_stay_in_their_block(
                    &indices[start_index as usize..end_index as usize],
                    pre.vertex_counts[pipeline.slot()],
                    vertex_tails[pipeline.slot()].len() / pipeline.vertex_stride(),
                ),
                "a slice's indices name the vertices it appended to its pipeline: {batch:?}"
            );
            segments.push(CachedSegment {
                pipeline,
                scissor,
                is_opaque,
                first_index: block_first_index + (start_index - slice_first_index),
                index_count: end_index - start_index,
                base_vertex: base_vertices[pipeline.slot()],
            });
        }

        Some((allocation, segments))
    }

    /// Drop the entire boundary cache after slot-space exhaustion
    /// (an allocation failed even after contents-preserving growth
    /// hit `MAX_CAPACITY_BYTES`). No buffer was replaced and no slot
    /// was invalidated — already-emitted draws this frame remain
    /// correct; the clear is purely to reclaim slot space so later
    /// frames can re-allocate. Boundaries resnapshot next frame. The
    /// raster snapshots made from the dropped entries go with them
    /// (PF-25).
    ///
    /// The frame retains nothing more after this. The ranges the clear
    /// returns are the ones the batches of the slices replayed earlier
    /// in the frame draw from, with the bytes they hold when the frame
    /// is submitted. A population later in the frame would be handed
    /// those ranges and copy its own bytes into them ahead of the
    /// frame's draws, and the earlier slice would show that geometry. So
    /// populations stay closed for the rest of the frame: each later
    /// slice of it is drawn from the frame's own buffers, and populates
    /// in the next frame, which opens them again as it begins.
    ///
    /// The entries populated earlier in this frame go with the others,
    /// and the copies queued for them with their blocks: their slices
    /// were drawn from the frame's own buffers, and nothing replayed
    /// them.
    fn clear_boundary_cache_on_exhaustion(&mut self) {
        tracing::warn!(
            "kui boundary buffers exhausted at max capacity; dropping all cache \
             entries to reclaim slot space (existing slots stayed valid this \
             frame). consider raising MAX_CAPACITY_BYTES if this fires often."
        );
        // Allocator ranges are returned to the free list; buffers and
        // their contents are untouched.
        //
        // PF-25: the raster snapshots go with the entries they were made
        // from. Everywhere else a snapshot is dropped with its entry
        // (`drop_boundary_entry`) or when the entry is populated again.
        // With every entry gone at once, the snapshot of a boundary that
        // does not come back had nothing left to drop it, and kept its
        // texture until the snapshot budget evicted it. A composite this
        // frame has already emitted holds its own reference to the
        // snapshot's bind group, so it still draws.
        self.drop_all_boundary_entries();
        self.boundary_populations_closed = true;
    }
}

/// Vertices in a frame's four per-pipeline vertex buffers, each at its
/// pipeline's [`GeometryPipeline::slot`].
fn vertex_counts(
    unified: &[UnifiedVertex],
    rounded_rect: &[RoundedRectVertex],
    line_aa: &[LineAAVertex],
    path_aa: &[PathAAVertex],
) -> [usize; GeometryPipeline::ALL.len()] {
    let mut counts = [0; GeometryPipeline::ALL.len()];
    counts[GeometryPipeline::Unified.slot()] = unified.len();
    counts[GeometryPipeline::RoundedRect.slot()] = rounded_rect.len();
    counts[GeometryPipeline::LineAA.slot()] = line_aa.len();
    counts[GeometryPipeline::PathAA.slot()] = path_aa.len();
    counts
}

/// The bytes of the vertices a slice appended to each of a frame's four
/// per-pipeline vertex buffers since `pre`, each at its pipeline's
/// [`GeometryPipeline::slot`].
fn vertex_tails<'a>(
    pre: &SnapshotState,
    unified: &'a [UnifiedVertex],
    rounded_rect: &'a [RoundedRectVertex],
    line_aa: &'a [LineAAVertex],
    path_aa: &'a [PathAAVertex],
) -> [&'a [u8]; GeometryPipeline::ALL.len()] {
    let from = |pipeline: GeometryPipeline| pre.vertex_counts[pipeline.slot()];
    let mut tails: [&[u8]; GeometryPipeline::ALL.len()] = [&[]; GeometryPipeline::ALL.len()];
    tails[GeometryPipeline::Unified.slot()] =
        bytemuck::cast_slice(&unified[from(GeometryPipeline::Unified)..]);
    tails[GeometryPipeline::RoundedRect.slot()] =
        bytemuck::cast_slice(&rounded_rect[from(GeometryPipeline::RoundedRect)..]);
    tails[GeometryPipeline::LineAA.slot()] =
        bytemuck::cast_slice(&line_aa[from(GeometryPipeline::LineAA)..]);
    tails[GeometryPipeline::PathAA.slot()] =
        bytemuck::cast_slice(&path_aa[from(GeometryPipeline::PathAA)..]);
    tails
}

/// Whether every index of a segment names a vertex its slice appended to
/// the segment's pipeline: one of the `appended` vertices from `pre_count`
/// on. Those are the vertices in the pipeline's block, and the only ones
/// the segment's base vertex takes an index to.
fn segment_indices_stay_in_their_block(indices: &[u32], pre_count: usize, appended: usize) -> bool {
    min_max_index(indices).is_some_and(|(min, max)| {
        pre_count <= min as usize && (max as usize) < pre_count + appended
    })
}

/// Bytes in a frame's four per-pipeline vertex buffers.
fn vertex_bytes(
    unified: &[UnifiedVertex],
    rounded_rect: &[RoundedRectVertex],
    line_aa: &[LineAAVertex],
    path_aa: &[PathAAVertex],
) -> usize {
    std::mem::size_of_val(unified)
        + std::mem::size_of_val(rounded_rect)
        + std::mem::size_of_val(line_aa)
        + std::mem::size_of_val(path_aa)
}

/// Whether the slice tessellated since `pre` put its first primitives into
/// the batch before it instead of a batch of its own (PF-9).
fn slice_extended_the_batch_before(batches: &[DrawBatch], pre: &SnapshotState) -> bool {
    let Some(before) = pre.batch_len.checked_sub(1) else {
        return false;
    };
    matches!(
        batches[before],
        DrawBatch::Geometry { end_index, .. } if end_index > pre.index_len as u32
    )
}

/// What populating the slice tessellated since `pre` would upload (PF-12):
/// the population gate's question, answered from the tessellation.
///
/// A segment is retained for every batch the slice pushed, and one more
/// when its first primitives extended the batch before it: the snapshot
/// splits that part off into a segment of its own
/// ([`split_batch_at_slice_start`]). The bytes are every vertex and index
/// the slice appended; `vertex_bytes_now` is [`vertex_bytes`] after it.
pub(super) fn upload_of_slice(
    pre: &SnapshotState,
    vertex_bytes_now: usize,
    indices: &[u32],
    batches: &[DrawBatch],
) -> Upload {
    let own_batches = batches.len() - pre.batch_len;
    let index_bytes = (indices.len() - pre.index_len) * std::mem::size_of::<u32>();
    Upload {
        segments: own_batches + usize::from(slice_extended_the_batch_before(batches, pre)),
        bytes: vertex_bytes_now - pre.vertex_bytes() + index_bytes,
    }
}

/// Give a populating slice batches of its own (PF-9).
///
/// A slice's first primitives coalesce into the batch before the slice
/// whenever the two share a batch key (pipeline, scissor, opacity, depth
/// mode, uniform override) and their indices are contiguous: the slice
/// before it was drawn uncached or populated with the same key. The
/// snapshot reads the slice's geometry from the batches pushed since
/// `pre`, so the coalesced part was never retained: a one-batch slice
/// kept no geometry at all and vanished from the next frame on.
///
/// Split that batch at the slice's first index. The earlier batch keeps
/// the indices from before the slice and the slice's part becomes a batch
/// of its own, which is also what this frame draws. A slice that follows
/// is split from this one the same way when it populates; one that does
/// not populate may coalesce into this slice's last batch, after the
/// snapshot was taken.
fn split_batch_at_slice_start(batches: &mut Vec<DrawBatch>, pre: &SnapshotState) {
    if !slice_extended_the_batch_before(batches, pre) {
        return;
    }
    let before = pre.batch_len - 1;
    let slice_start = pre.index_len as u32;
    let mut own = batches[before];
    let (
        DrawBatch::Geometry { end_index, .. },
        DrawBatch::Geometry {
            start_index: own_start,
            ..
        },
    ) = (&mut batches[before], &mut own)
    else {
        return;
    };
    *end_index = slice_start;
    *own_start = slice_start;
    batches.insert(pre.batch_len, own);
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

/// Whether an entry populated under the ancestor clip `populated` holds
/// everything a slice under the ancestor clip `current` shows (PF-17).
///
/// Both are physical-pixel `[left, top, right, bottom]` clips in the
/// tessellators' encoding, `bottom < 0.0` meaning no clip
/// ([`UnifiedVertex::NO_CLIP`](super::super::types::UnifiedVertex::NO_CLIP)).
///
/// A slice recorded under a clip holds the primitives that reach into the
/// clip and no others, and its population scissors every segment to that
/// clip. So:
///
/// - a population with no clip holds the whole capture, and covers
///   everything;
/// - a population under a clip covers that clip and every clip inside it;
/// - nothing but a population with no clip covers a slice with no clip.
///
/// The clips are compared as they were recorded, not as scissors. A
/// scissor is rounded out to whole pixels and clamped to the viewport, and
/// two clips with the same scissor do not cut the same primitives out of a
/// body. A clip that grows only outside the viewport is therefore not
/// covered either: the entry is populated again, which costs an upload and
/// never a wrong pixel.
#[inline]
pub(super) fn clip_covers(populated: [f32; 4], current: [f32; 4]) -> bool {
    if populated[3] < 0.0 {
        return true;
    }
    current[3] >= 0.0
        && populated[0] <= current[0]
        && populated[1] <= current[1]
        && populated[2] >= current[2]
        && populated[3] >= current[3]
}

/// Outcome of the cache-hit bookkeeping pass.
///
/// Returned by [`UnifiedRenderer::handle_cache_hit_bookkeeping`] so
/// the caller can act on the decisions *after* the mutable borrow of
/// `boundary_geometry_cache` ends — letting it acquire other `&mut self`
/// borrows (e.g. `boundary_raster_cache.remove(...)`,
/// `scratch_boundary_raster_capture_jobs.push(...)`).
pub(super) struct CacheHitDecision {
    /// An entry was found, of the frame's cache version and of the slice's
    /// capture, populated under a clip that covers the slice's: the slice
    /// replays it.
    handled: bool,
    /// An entry was found, but it does not hold what the slice shows: it
    /// was populated from another capture of the boundary (PF-1), or under
    /// an ancestor clip that did not cover the slice's (PF-17). The caller
    /// drops it; nothing of it is replayed.
    stale_entry: bool,
    /// An entry was found that holds what the slice shows, but this frame
    /// populated it and its blocks hold nothing yet
    /// ([`BoundaryGeometryCache::copies_pending`]). It is not replayed
    /// and not populated again: the slice is drawn from the frame's own
    /// buffers.
    copies_pending: bool,
    /// The slice shows another body of the capture than the one the
    /// boundary's raster snapshot was made from: the caller drops the
    /// snapshot.
    demote_snapshot: bool,
    /// Boundary just reached `PROMOTION_THRESHOLD` consecutive cache
    /// hits. Capture job to enqueue.
    enqueue_capture: Option<super::boundary_raster_cache::RasterCaptureJob>,
    /// Boundary is already promoted, the snapshot is present in
    /// `boundary_raster_cache`, and the boundary stands a whole number of
    /// physical pixels from where it was captured. Emit a composite of the
    /// snapshot from this physical pixel
    /// ([`composite_origin`](super::boundary_raster_cache::composite_origin)).
    emit_composite_at: Option<[f32; 2]>,
}

/// Note the paint bounds of the body a cache-hit slice shows on its
/// `BoundaryGeometryCache` entry, and return whether the boundary's raster
/// snapshot must be dropped.
///
/// `captured` are the bounds where the body's primitives sit, which is
/// where the boundary was captured (`None` for a body that has no bounds
/// that can be measured). `replay_delta` is the slice's: how far the
/// boundary has moved from there.
///
/// - **The same body** (`captured` is what the entry had). It has at most
///   moved, by the `replay_delta`, and a snapshot of it still shows what
///   it showed. `entry.paint_bounds` follows the move, so that the
///   composite lands where the boundary is; `raster_promoted` and
///   `consecutive_cache_hits` stay. Returns `false`.
///
/// - **Another body** (`captured` differs). A hit replays its capture
///   unchanged, so this is the same capture cut by another ancestor clip:
///   a slice recorded under a clip holds the primitives that reach into
///   it, and no others. A snapshot is a picture of the entry's geometry
///   over the bounds of the body of the hit that made it, and the
///   composite puts it where the current bounds begin: over this body's
///   it would show another part of the capture, or the right part cut to
///   the wrong size. The count of hits starts over, and `raster_promoted`
///   and `too_large_for_a_snapshot` are cleared: the hit that reaches the
///   threshold again measures this body. Returns `true` iff the boundary
///   was promoted.
///
/// Bodies are told apart by where they sit, not by how large they are. A
/// change of the current bounds that kept their size used to pass for a
/// move, and two bodies of one capture can be equally large: a clip that
/// jumped from one of two same-sized children to the other left the first
/// one's snapshot composited where the second one stands. Only a
/// `replay_delta` moves a body, and it does not move `captured`.
#[cfg(test)]
pub(super) fn apply_paint_bounds_drift_for_test(
    entry: &mut super::boundary_cache::BoundaryGeometryCache,
    captured: Option<crate::layout::Rect>,
    replay_delta: Option<crate::layout::Transform2D>,
) -> bool {
    apply_paint_bounds_drift(entry, captured, replay_delta)
}

fn apply_paint_bounds_drift(
    entry: &mut super::boundary_cache::BoundaryGeometryCache,
    captured: Option<crate::layout::Rect>,
    replay_delta: Option<crate::layout::Transform2D>,
) -> bool {
    let another_body = entry.captured_paint_bounds != captured;
    entry.captured_paint_bounds = captured;
    entry.paint_bounds = match (captured, replay_delta) {
        (Some(bounds), Some(delta)) => Some(bounds.translate(delta.tx(), delta.ty())),
        (bounds, _) => bounds,
    };
    if !another_body {
        return false;
    }
    let was_promoted = entry.raster_promoted;
    entry.raster_promoted = false;
    entry.too_large_for_a_snapshot = false;
    entry.consecutive_cache_hits = 0;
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
    /// unwrapped by [`Self::try_handle_boundary_slice`]. `effective_clip`
    /// is the slice's resolved ancestor clip: the wrapper's, or none.
    pub(super) fn handle_cache_hit_bookkeeping(
        &mut self,
        slice: &crate::render::BoundarySlice,
        body: &[crate::render::Primitive],
        effective_clip: [f32; 4],
        cache_version: super::boundary_cache::CacheVersion,
    ) -> CacheHitDecision {
        let mut decision = CacheHitDecision {
            handled: false,
            stale_entry: false,
            copies_pending: false,
            demote_snapshot: false,
            enqueue_capture: None,
            emit_composite_at: None,
        };

        let snapshot = self
            .boundary_raster_cache
            .get(slice.boundary_id)
            .map(|snapshot| (snapshot.origin, snapshot.rounded_rect_edges));
        let max_snapshot_side = self.scratch_textures.max_dimension();
        // Built before the `&mut` cache-entry borrow below (the
        // measurer only clones the shared TextSystem Arc).
        let text_measurer = self.text_measurer();

        let Some(entry) = self.boundary_geometry_cache.get_mut(&slice.boundary_id) else {
            return decision;
        };
        if entry.version != cache_version {
            return decision;
        }
        if entry.capture_id != slice.capture_id
            || !clip_covers(entry.populated_clip, effective_clip)
        {
            decision.stale_entry = true;
            return decision;
        }
        if entry.copies_pending {
            decision.copies_pending = true;
            return decision;
        }
        decision.handled = true;
        entry.last_used_frame = self.frame_counter;
        entry.consecutive_cache_hits = entry
            .consecutive_cache_hits
            .saturating_add(1)
            .min(crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD);

        // The fold gives the bounds where the body's primitives sit,
        // which is where the boundary was captured and where the retained
        // vertices are: a raster capture renders from there, and a body
        // is known again by them. Same text-aware fold as the snapshot
        // site (audit E10): a text-blind observation here would
        // permanently disagree with the bounds the population stored and
        // demote the snapshot every frame.
        //
        // Wave 1 Phase 6: when the producer pushed primitives unchanged
        // and annotated the slice with a translate-only `replay_delta`,
        // the boundary now stands that far from them. The bounds moved
        // by the delta become `entry.paint_bounds`, which is where the
        // composite lands the snapshot.
        let captured_bounds = super::paint_bounds_of_primitives(body, Some(&text_measurer));
        if apply_paint_bounds_drift(entry, captured_bounds, slice.replay_delta) {
            decision.demote_snapshot = true;
        }

        // A promoted boundary whose snapshot the raster cache evicted to
        // stay within its byte budget takes neither arm below: it replays
        // its retained geometry for as long as its entry lives, and no new
        // snapshot of it is captured. A new one, with the cache full,
        // would evict another snapshot that is composited on every frame,
        // and that boundary would queue a capture in turn: a capture pass
        // every few frames.
        let scale_factor = f32::from_bits(cache_version.scale_factor_bits);
        if entry.raster_promoted
            && let Some((origin, rounded_rect_edges)) = snapshot
        {
            // The snapshot holds whole pixels of the frame its body was
            // captured in, and is composited only where each of its texels
            // is a pixel of this frame: a whole number of physical pixels
            // from there. A snapshot that holds a rounded rect's edge is
            // composited only after an even number of them, which costs a
            // replay and never a pixel (`composite_origin`). Any other hit
            // replays the retained geometry, which draws the body where it
            // is.
            decision.emit_composite_at =
                captured_bounds
                    .zip(entry.paint_bounds)
                    .and_then(|(captured, now)| {
                        super::boundary_raster_cache::composite_origin(
                            origin,
                            captured,
                            now,
                            slice.replay_delta,
                            scale_factor,
                            rounded_rect_edges,
                        )
                    });
        } else if entry.consecutive_cache_hits
            == crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD
            && !entry.raster_promoted
            && !entry.too_large_for_a_snapshot
            && let Some(paint_bounds) = captured_bounds
        {
            // A boundary larger than a scratch texture can be is not
            // promoted: its snapshot would hold a part of it only (see
            // `snapshot_fits`). The hit that finds so marks the entry, and
            // the boundary replays its retained geometry from then on with
            // no measure of its body on each hit. A capture is not cut to
            // the window, so nothing else bounds what a boundary's paint
            // bounds can be.
            //
            // The snapshot holds what the body draws, which reaches past
            // its paint bounds where a path is stroked, and is never
            // smaller than them: a body whose paint bounds do not fit is
            // not walked for its strokes.
            let fits = |bounds| {
                super::boundary_raster_cache::snapshot_fits(bounds, scale_factor, max_snapshot_side)
            };
            let drawn = if fits(paint_bounds) {
                #[cfg(test)]
                {
                    self.boundary_snapshot_measures += 1;
                }
                Some(super::boundary_raster_cache::snapshot_bounds(
                    body,
                    paint_bounds,
                ))
                .filter(|&drawn| fits(drawn))
            } else {
                None
            };
            let Some(drawn) = drawn else {
                entry.too_large_for_a_snapshot = true;
                return decision;
            };
            // PF-18: the capture pass draws the entry's retained vertices,
            // and those sit where the boundary was captured.
            // `entry.paint_bounds` is where the boundary is now, which the
            // composite goes by. As the capture's origin it rendered the
            // snapshot `replay_delta` away from the content whenever a
            // boundary reached the threshold after it had moved: nothing
            // of it when it had moved by more than its size, a shifted
            // part otherwise. The two rects differ by that translation
            // alone (the drift above just set `entry.paint_bounds` to the
            // moved one), and the composite puts the snapshot's pixels as
            // far from where they were captured.
            decision.enqueue_capture = Some(super::boundary_raster_cache::RasterCaptureJob {
                boundary_id: slice.boundary_id,
                capture_id: slice.capture_id,
                segments: entry.segments.clone(),
                capture_bounds: drawn,
                scale_factor,
            });
        }

        decision
    }

    /// Push a `DrawBatch::RasterCacheComposite` for a promoted
    /// boundary whose snapshot is present in `boundary_raster_cache`.
    /// Returns `true` if the composite was emitted, `false` if the
    /// snapshot was unexpectedly missing (caller should fall back to
    /// the per-segment emission).
    ///
    /// The snapshot's used texels go on as many physical pixels of the
    /// frame, from `origin_px` on: a whole pixel, which the caller has
    /// from
    /// [`composite_origin`](super::boundary_raster_cache::composite_origin).
    /// The snapshot is never stretched, and each pixel shows one texel.
    pub(super) fn emit_raster_cache_composite(
        &mut self,
        slice: &crate::render::BoundarySlice,
        origin_px: [f32; 2],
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
            origin_px[0],
            origin_px[1],
            origin_px[0] + used_size.0 as f32,
            origin_px[1] + used_size.1 as f32,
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
