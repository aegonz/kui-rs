//! Render-context state stacks: scopes, clipping, transforms, group
//! recording, primitive-id allocation, and per-frame teardown.
//!
//! These methods live on [`super::RenderContext`] but are isolated here so
//! `context.rs` can focus on the struct definition, constructors,
//! accessors, and layer-tree assembly. Visibility on a few helpers
//! (`next_primitive_id`, `shrink_primitive_buffer`) is widened to
//! `pub(super)` so the sibling [`primitive_emitters`](super::primitive_emitters)
//! and `tests` modules can call them.

use std::cell::OnceCell;

use crate::interaction::ElementId;
use crate::layout::{CullStats, Point, Rect, Transform2D, Viewport};

use super::super::primitives::{GroupEffect, Primitive, VectorSupersamplingPolicy};
use super::super::property_tree::PropertyNodeRefs;
use super::super::{BoundaryCaptureId, BoundarySlice, PrimitiveId, PrimitiveScope};
use super::{
    ClipRegion, PRIMITIVE_KEY_OFFSET, PRIMITIVE_KEY_PRIME, PrimitiveKeyState, PrimitiveScopeState,
    RenderContext,
};

impl RenderContext {
    /// Run rendering with a stable element owner scope.
    ///
    /// Framework-managed [`ElementNode`](crate::component::ElementNode)
    /// calls this automatically. Custom render hosts can use it when they
    /// need stable primitive identities outside the normal element tree.
    pub fn with_element_scope<R>(
        &mut self,
        element_id: ElementId,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.primitive_scope_stack.push(PrimitiveScopeState {
            scope: PrimitiveScope::Element(element_id),
            next_ordinal: 0,
        });
        let result = f(self);
        self.primitive_scope_stack.pop();
        result
    }

    /// `true` when the current recording position can host a
    /// [`BoundarySlice`] — no group-recording helper is open, so any
    /// `start..end` range captured at this moment will still be valid
    /// against `self.primitives` when the damage diff runs.
    ///
    /// **Why this exists.** Four helpers drain the primitive vec from
    /// their captured `start` to the current length on closure return,
    /// replacing the drained range with a single wrapping primitive:
    ///
    /// - [`with_blur`](Self::with_blur) → `Primitive::Group { effect: Blur }`
    /// - [`with_compositing_group`](Self::with_compositing_group) →
    ///   `Primitive::compositing_group`
    /// - [`with_clip`](Self::with_clip) → `Primitive::clipped_group`
    ///   (via `pop_clip`)
    /// - [`record_to_buffer`](Self::record_to_buffer) → returns the
    ///   drained range as `Vec<Primitive>` without re-emitting
    ///
    /// A [`BoundarySlice`] recorded inside the first three scopes would
    /// reference indices that the post-`f` drain invalidates, and the
    /// next frame's damage diff would panic at the safe-Rust slice
    /// operation `&current[slice.start..slice.end]` — those helpers
    /// bump `group_record_depth`, which suppresses slice recording.
    ///
    /// [`with_clip`] is the deliberate exception (audit C-020): its
    /// drain ([`pop_clip`](Self::pop_clip)) is slice-aware. Each slice
    /// recorded since the matching push survives as its own
    /// `Primitive::clipped_group` with the slice remapped to cover
    /// exactly that group, so slice indices stay valid and boundary
    /// caching (damage-skip, GPU geometry replay, raster promotion)
    /// works inside ScrollView / VirtualGrid clips instead of silently
    /// no-opping. **A new drainer that doesn't bump
    /// `group_record_depth` must either extend this predicate or make
    /// its drain slice-preserving like `pop_clip`** — the property test
    /// in `tests::group_effects::every_drain_helper_keeps_nested_boundary_slices_valid`
    /// catches the omission by enumerating every drainer and asserting
    /// slice validity after the drain.
    #[inline]
    pub(super) fn can_record_boundary_slice(&self) -> bool {
        self.group_record_depth == 0
    }

    /// Whether a [`BoundarySlice`] recorded at this point in the
    /// stream would actually be kept — i.e. whether
    /// [`with_repaint_boundary_slice`](Self::with_repaint_boundary_slice)
    /// would return a token for a non-empty body. `false` inside any
    /// group-recording helper
    /// ([`can_record_boundary_slice`](Self::can_record_boundary_slice))
    /// and inside another boundary's slice closure.
    ///
    /// `RepaintBoundary::render` consults this on a drifted cache hit
    /// (audit C-066): the translate-only replay arm encodes the drift
    /// solely in the slice's `replay_delta` annotation, so wherever
    /// the slice would be suppressed the hit must degrade to a
    /// re-capture instead of silently replaying captured-position
    /// bytes.
    #[inline]
    pub fn boundary_slice_would_record(&self) -> bool {
        !self.inside_repaint_boundary && self.can_record_boundary_slice()
    }

    /// Annotate the primitives emitted by `f` as a single
    /// [`RepaintBoundary`][rb] slice. The damage tracker uses these
    /// annotations to iterate per-boundary and skip the per-primitive
    /// diff when `cache_hit` is `true`. Nested boundaries that are
    /// rendered inside an outer cache-miss slice produce their own
    /// inner slices; an outer cache-hit slice replays cached primitives
    /// without re-entering inner boundary code, so no inner annotation
    /// is emitted for that frame.
    ///
    /// `capture_id` names the capture the emitted primitives come from
    /// (see [`BoundaryCaptureId`]): take a new one with
    /// [`BoundaryCaptureId::next`] whenever the primitives change, which
    /// is every `cache_hit = false` call, and pass the same one for as
    /// long as `f` emits the same primitives again (`cache_hit = true`).
    ///
    /// Equivalent to
    /// [`with_repaint_boundary_slice`](Self::with_repaint_boundary_slice)
    /// with `replay_delta = None` and its token dropped: the primitives
    /// already encode the current frame's outer transform.
    ///
    /// [rb]: crate::composites::RepaintBoundary
    pub fn with_repaint_boundary<R>(
        &mut self,
        boundary_id: ElementId,
        capture_id: BoundaryCaptureId,
        cache_hit: bool,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.with_repaint_boundary_slice(boundary_id, capture_id, cache_hit, None, f)
            .0
    }

    /// Token-returning form of
    /// [`with_repaint_boundary`](Self::with_repaint_boundary) (audit D4),
    /// which can also annotate the slice with an outer-transform delta.
    ///
    /// `replay_delta` is for a cache hit whose outer transform has moved
    /// by a pure translation since the capture (Wave 1 Phase 6): `f`
    /// emits the captured primitives unchanged, and the renderer draws
    /// them `replay_delta` away from where they were captured, on every
    /// path that draws the slice. Everything `f` emits is then taken to
    /// sit where the boundary was captured, clip groups included, so do
    /// not pass a delta under an open clip: capture again there, as
    /// `RepaintBoundary` does. `None` means the primitives encode the
    /// current frame's transform. A drift that is more than a
    /// translation has no delta either: it is a new capture.
    ///
    /// Returns the closure result plus a [`BoundarySliceToken`] when a
    /// [`BoundarySlice`] was actually recorded: `None` when slice
    /// emission was suppressed (rendered inside a group-recording helper
    /// / another boundary, or an empty body). An open CLIP no longer
    /// suppresses recording (audit C-020): `pop_clip` preserves the slice
    /// as its own clipped group.
    /// `RepaintBoundary::render` submits its `Arc<Layer>` through
    /// [`submit_boundary_layer`](Self::submit_boundary_layer) ONLY when
    /// it holds a token; tokenless boundaries render inline and the
    /// non-boundary tail diff owns their damage.
    ///
    /// A suppressed slice still needs its `capture_id` kept by the
    /// producer: a later frame may record the same capture as a slice,
    /// and that slice must carry the id of the capture it replays.
    pub fn with_repaint_boundary_slice<R>(
        &mut self,
        boundary_id: ElementId,
        capture_id: BoundaryCaptureId,
        cache_hit: bool,
        replay_delta: Option<Transform2D>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> (R, Option<super::BoundarySliceToken>) {
        let was_inside = self.inside_repaint_boundary;
        let start = self.primitives.len();
        self.inside_repaint_boundary = true;
        let result = f(self);
        let end = self.primitives.len();
        self.inside_repaint_boundary = was_inside;
        // Only record slices whose `start..end` range will remain valid
        // through the rest of primitive recording — see
        // [`Self::can_record_boundary_slice`] for the full invariant
        // and the list of drain helpers it gates against. An open clip
        // no longer suppresses recording (audit C-020): `pop_clip`
        // preserves each recorded slice as its own clipped group and
        // remaps the indices. `inside_repaint_boundary` was restored
        // above, so [`Self::boundary_slice_would_record`] is exactly
        // the gate here — keeping it the SAME predicate the
        // degrade-to-miss guard in `RepaintBoundary::render` consults
        // (audit C-066) is what guarantees a drifted translate-only
        // replay is never emitted where its slice would be suppressed.
        let token = if end > start && self.boundary_slice_would_record() {
            // Recording appends in stream order: a new slice's range
            // always starts at or past the previous slice's end (the
            // previous boundary's closure finished before this one's
            // began, and drains only ever shrink the region between
            // them). `pop_clip`'s slice-preserving drain relies on the
            // vec being sorted by `start` with pairwise-disjoint ranges.
            debug_assert!(
                self.boundary_slices
                    .last()
                    .is_none_or(|previous| previous.end <= start),
                "boundary slices must be recorded in stream order"
            );
            self.boundary_slices.push(BoundarySlice {
                boundary_id,
                capture_id,
                start,
                end,
                cache_hit,
                replay_delta,
            });
            Some(super::BoundarySliceToken {
                index: self.boundary_slices.len() - 1,
            })
        } else {
            None
        };
        (result, token)
    }

    /// Run rendering with an explicit primitive key prefix.
    ///
    /// This is the escape hatch for custom drawing that emits primitives in a
    /// conditionally changing order. The key should be stable for the visual
    /// item being emitted; primitives inside the closure still get a local
    /// ordinal under that key.
    pub fn with_primitive_key<R>(&mut self, key: u64, f: impl FnOnce(&mut Self) -> R) -> R {
        self.primitive_key_stack.push(PrimitiveKeyState {
            key,
            next_ordinal: 0,
        });
        let result = f(self);
        self.primitive_key_stack.pop();
        result
    }

    /// Get the effective viewport (intersection of viewport and current clip).
    #[inline]
    pub fn effective_viewport(&self) -> Viewport {
        if let Some(clip) = self.current_clip {
            self.viewport.intersect(clip).unwrap_or(Viewport::ZERO)
        } else {
            self.viewport
        }
    }

    /// Check if bounds should be rendered (visibility culling).
    ///
    /// Returns `true` if the bounds might be visible, accounting for
    /// both the viewport and current clip region.
    #[inline]
    pub fn should_render(&self, bounds: Rect) -> bool {
        // Check against viewport first
        if !self.viewport.is_visible(bounds) {
            return false;
        }

        // Check against current clip if set
        if let Some(clip) = self.current_clip {
            bounds.intersects(&clip)
        } else {
            true
        }
    }

    /// Record an element for cull statistics.
    #[inline]
    pub fn record_cull(&mut self, was_rendered: bool) {
        self.cull_stats.record_element(was_rendered);
    }

    /// Get the current cull statistics.
    #[inline]
    pub fn cull_stats(&self) -> CullStats {
        self.cull_stats
    }

    /// Get a mutable reference to cull statistics.
    #[inline]
    pub fn cull_stats_mut(&mut self) -> &mut CullStats {
        &mut self.cull_stats
    }

    /// Reset cull statistics.
    #[inline]
    pub fn reset_cull_stats(&mut self) {
        self.cull_stats.reset();
    }

    /// Push a clip region onto the stack.
    ///
    /// The clip rect is transformed by the current transform before being stored.
    /// This ensures that clipping works correctly with translated/transformed content.
    pub fn push_clip(&mut self, rect: Rect) {
        // Transform the clip rect to screen space using current transform
        let transformed_rect = self.transform_rect(rect);
        self.clip_stack.push(ClipRegion {
            rect: transformed_rect,
            start_index: self.primitives.len(),
        });
        self.property_ref_stack.push(self.current_property_refs);
        let clip = self.property_trees.append_clip(
            self.current_property_refs.clip,
            self.current_property_refs.transform,
            rect,
            None,
        );
        self.current_property_refs.clip = clip;
        self.update_current_clip();
        // Defensive: today's `build_display_list` only reads primitives,
        // primitive_ids, and overrides — appending a clip node doesn't
        // change that snapshot, so the cache is technically still valid.
        // But Wave 1 (property-tree-aware DL headers) will start depending
        // on tree state for visual bounds; clearing the cache here keeps
        // the invariant honest and matches the existing pattern in
        // `add` / `merge` / `drain_primitive_metadata_from`.
        #[cfg(test)]
        {
            self.display_list_cache = OnceCell::new();
        }
    }

    /// Pop a clip region from the stack.
    ///
    /// All primitives added since the corresponding `push_clip` are collected
    /// into a single [`Primitive::Group`](crate::render::Primitive::Group) with the effective clip rect. This avoids
    /// wrapping each primitive individually.
    ///
    /// **Scratch-Vec pooling.** The wrapped children are drained into a
    /// `Vec<Primitive>` taken from
    /// [`clip_scratch_pool`](super::RenderContext::clip_scratch_pool) (or
    /// allocated fresh on the first pop_clip of the program); on the next
    /// [`clear`](Self::clear) the children buffer is reclaimed back into
    /// the pool. Steady-state `pop_clip` is zero-alloc — see
    /// `render::context::tests::clip::pop_clip_reuses_pooled_scratch_vec_across_frames`
    /// for the regression test. dhat-heap attributed ~277 allocs / 30
    /// frames to `drain(start..).collect()` on the
    /// `chart_replay_spy_baseline` workload before the pool landed.
    pub fn pop_clip(&mut self) {
        if let Some(region) = self.clip_stack.pop() {
            // current_clip still reflects the pre-pop state (all clips including the
            // one being removed). This is the correct effective clip for the children.
            let effective_clip = self.current_clip.unwrap_or(region.rect);
            let start = region.start_index;
            if start < self.primitives.len() {
                // audit C-020: every boundary slice recorded since the
                // matching push (all have `slice.start >= start`; the
                // vec is sorted by `start`) must survive this drain
                // with valid indices. The common no-boundary case takes
                // the original single-group fast path below.
                let first_slice = self
                    .boundary_slices
                    .partition_point(|slice| slice.start < start);
                if first_slice < self.boundary_slices.len() {
                    self.drain_clip_preserving_slices(start, effective_clip, first_slice);
                } else {
                    // Take a recycled scratch Vec from the pool when warm;
                    // fall back to a fresh empty Vec only on the very first
                    // pop_clip (or after the pool has been completely
                    // drained by an unusually deep frame). `extend` reuses
                    // the recycled buffer's capacity, so the drain doesn't
                    // re-allocate as long as the prior cycle had at least as
                    // much capacity as this one needs.
                    let mut children = self.clip_scratch_pool.pop().unwrap_or_default();
                    children.extend(self.primitives.drain(start..));
                    self.drain_primitive_metadata_from(start);
                    self.add(Primitive::clipped_group(children, effective_clip));
                }
            }
            self.update_current_clip();
            if let Some(previous_refs) = self.property_ref_stack.pop() {
                self.current_property_refs = previous_refs;
            }
        }
    }

    /// Slice-preserving variant of [`pop_clip`](Self::pop_clip)'s drain
    /// (audit C-020).
    ///
    /// Invariants on entry (pinned by the `debug_assert!`s in
    /// [`with_repaint_boundary_slice`](Self::with_repaint_boundary_slice)
    /// and below):
    /// - `self.boundary_slices[first_slice..]` all lie inside
    ///   `start..self.primitives.len()` (they were recorded after the
    ///   matching `push_clip`),
    /// - the vec is sorted by `start` with pairwise-disjoint ranges
    ///   (recording appends in stream order; nesting is suppressed by
    ///   `inside_repaint_boundary`).
    ///
    /// The drained range is rebuilt as an alternating run of segments:
    ///
    /// - **Gap segments** (primitives outside every slice) are wrapped
    ///   into one `Primitive::clipped_group` each, exactly like the
    ///   fast path: per-primitive ids and property-ref overrides are
    ///   dropped and the group takes a fresh id via [`Self::add`].
    /// - **Slice segments** become their own `clipped_group`, and the
    ///   slice is remapped to cover exactly that group primitive — its
    ///   `start..end` stays valid against the flat stream, and the
    ///   group's clip keeps the damage tracker's bounds for the
    ///   boundary inside the clip (`group_damage_bounds` intersects
    ///   with `group.clip`). The wrapper is pushed directly instead of
    ///   through `add` because `add`'s clip culling could drop it (a
    ///   group whose AABB is unknown, e.g. text-only content) and leave
    ///   the slice pointing at a neighbour. A slice segment that is
    ///   ALREADY a lone clip-only group — wrapped by an inner
    ///   `pop_clip`, whose effective clip was the full stack
    ///   intersection and therefore a subset of ours — moves verbatim,
    ///   keeping its id and property-ref override; re-wrapping it would
    ///   add nothing semantically.
    #[allow(
        clippy::iter_with_drain,
        reason = "the tail buffers are pooled scratch storage — `drain(..)` \
                  keeps their capacity for the next pop_clip, `into_iter()` \
                  would free it and defeat the zero-alloc steady state"
    )]
    fn drain_clip_preserving_slices(
        &mut self,
        start: usize,
        effective_clip: Rect,
        first_slice: usize,
    ) {
        let total = self.primitives.len();
        // Record the pre-drain peak exactly like
        // `drain_primitive_metadata_from` — the windowed shrink policy
        // must see real mid-frame usage, not the post-wrap length.
        self.primitive_highwater = self.primitive_highwater.max(self.primitive_ids.len());
        #[cfg(test)]
        {
            self.display_list_cache = OnceCell::new();
        }

        // Move the drained tail (primitives + ids + sparse overrides)
        // into scratch storage; the loop below re-appends segments in
        // stream order. All three buffers are pooled/persistent so the
        // steady state stays allocation-free like the fast path.
        let mut tail_prims = self.clip_scratch_pool.pop().unwrap_or_default();
        tail_prims.extend(self.primitives.drain(start..));
        let mut tail_ids = std::mem::take(&mut self.slice_preserve_ids_scratch);
        tail_ids.extend(self.primitive_ids.drain(start..));
        let mut tail_overrides = std::mem::take(&mut self.slice_preserve_overrides_scratch);
        debug_assert!(tail_overrides.is_empty());
        self.primitive_property_ref_overrides
            .retain(|(index, refs)| {
                if *index >= start {
                    tail_overrides.push((*index - start, *refs));
                    false
                } else {
                    true
                }
            });

        let mut prims_iter = tail_prims.drain(..);
        let mut ids_iter = tail_ids.drain(..);
        // Cursor over `tail_overrides` (sorted ascending by relative
        // index); overrides inside gap / re-wrapped segments are
        // dropped, overrides on verbatim-moved wrappers are re-based.
        let mut override_cursor = 0usize;

        // `rel` = consumed prefix of the drained tail, i.e. the current
        // position relative to `start` in the ORIGINAL stream.
        let mut rel = 0usize;
        for slice_index in first_slice..self.boundary_slices.len() {
            let (slice_start, slice_end) = {
                let slice = &self.boundary_slices[slice_index];
                (slice.start, slice.end)
            };
            debug_assert!(
                slice_start >= start + rel && slice_end <= total,
                "boundary slice {slice_start}..{slice_end} escapes the clip drain \
                 range {start}..{total} (recording out of stream order?)"
            );
            let gap_len = slice_start - start - rel;
            if gap_len > 0 {
                let mut children = self.clip_scratch_pool.pop().unwrap_or_default();
                children.extend(prims_iter.by_ref().take(gap_len));
                ids_iter.by_ref().take(gap_len).for_each(drop);
                self.add(Primitive::clipped_group(children, effective_clip));
                rel += gap_len;
            }
            while override_cursor < tail_overrides.len() && tail_overrides[override_cursor].0 < rel
            {
                override_cursor += 1;
            }

            let slice_len = slice_end - slice_start;
            let new_start = self.primitives.len();
            if slice_len == 1 {
                let primitive = prims_iter
                    .next()
                    .expect("slice segment must be inside the drained tail");
                let id = ids_iter
                    .next()
                    .expect("primitive ids parallel the primitive buffer");
                let already_wrapped = matches!(
                    &primitive,
                    Primitive::Group(group) if group.effect.is_none() && group.clip.is_some()
                );
                if already_wrapped {
                    self.primitives.push(primitive);
                    self.primitive_ids.push(id);
                    if override_cursor < tail_overrides.len()
                        && tail_overrides[override_cursor].0 == rel
                    {
                        self.primitive_property_ref_overrides
                            .push((new_start, tail_overrides[override_cursor].1));
                        override_cursor += 1;
                    }
                } else {
                    let mut children = self.clip_scratch_pool.pop().unwrap_or_default();
                    children.push(primitive);
                    self.push_slice_wrapper_group(children, effective_clip);
                }
            } else {
                let mut children = self.clip_scratch_pool.pop().unwrap_or_default();
                children.extend(prims_iter.by_ref().take(slice_len));
                ids_iter.by_ref().take(slice_len).for_each(drop);
                self.push_slice_wrapper_group(children, effective_clip);
            }
            rel += slice_len;
            while override_cursor < tail_overrides.len() && tail_overrides[override_cursor].0 < rel
            {
                override_cursor += 1;
            }

            let slice = &mut self.boundary_slices[slice_index];
            slice.start = new_start;
            slice.end = new_start + 1;
        }

        // Trailing gap after the last slice.
        if start + rel < total {
            let mut children = self.clip_scratch_pool.pop().unwrap_or_default();
            children.extend(prims_iter.by_ref());
            ids_iter.by_ref().for_each(drop);
            self.add(Primitive::clipped_group(children, effective_clip));
        }

        // Hand the (empty, capacity-retaining) scratch buffers back.
        drop(prims_iter);
        drop(ids_iter);
        if self.clip_scratch_pool.len() < Self::CLIP_SCRATCH_POOL_CAP {
            self.clip_scratch_pool.push(tail_prims);
        }
        self.slice_preserve_ids_scratch = tail_ids;
        tail_overrides.clear();
        self.slice_preserve_overrides_scratch = tail_overrides;
    }

    /// Push a slice-owned `clipped_group` wrapper WITHOUT `add`'s clip
    /// culling (see [`Self::drain_clip_preserving_slices`]): the slice
    /// remap depends on the wrapper landing at the recorded index, so
    /// it must be pushed unconditionally.
    fn push_slice_wrapper_group(&mut self, children: Vec<Primitive>, effective_clip: Rect) {
        let id = self.next_primitive_id();
        let index = self.primitives.len();
        self.primitives
            .push(Primitive::clipped_group(children, effective_clip));
        self.primitive_ids.push(id);
        self.record_primitive_property_refs(index);
    }

    /// Update the current effective clip.
    fn update_current_clip(&mut self) {
        if self.clip_stack.is_empty() {
            self.current_clip = None;
        } else {
            let mut clip = self.clip_stack[0].rect;
            for region in &self.clip_stack[1..] {
                if let Some(intersection) = clip.intersection(&region.rect) {
                    clip = intersection;
                } else {
                    // Clips don't intersect - everything is clipped
                    clip = Rect::ZERO;
                    break;
                }
            }
            self.current_clip = Some(clip);
        }
    }

    /// KUI v2 A5: run `f` as if the clip stack held only `clip` (`None`: no
    /// clip), then put the stack back. The repaint-boundary replay check
    /// records its fresh capture under the clip the cache was captured
    /// under, which a replay under a narrower clip no longer has on the
    /// stack. Property-tree refs are left alone: the check drains what `f`
    /// records with [`Self::record_to_buffer`].
    #[cfg(feature = "incremental-oracle")]
    pub(crate) fn with_oracle_clip<R>(
        &mut self,
        clip: Option<Rect>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let regions = clip
            .map(|rect| {
                vec![super::ClipRegion {
                    rect,
                    start_index: self.primitives.len(),
                }]
            })
            .unwrap_or_default();
        let saved_stack = std::mem::replace(&mut self.clip_stack, regions);
        let saved_clip = self.current_clip;
        self.update_current_clip();
        let result = f(self);
        self.clip_stack = saved_stack;
        self.current_clip = saved_clip;
        result
    }

    /// Execute a closure with a clip region, then restore.
    #[inline]
    pub fn with_clip<F, R>(&mut self, rect: Rect, f: F) -> R
    where
        F: FnOnce(&mut Self) -> R,
    {
        self.push_clip(rect);
        let result = f(self);
        self.pop_clip();
        result
    }

    /// Execute `f` and wrap the resulting primitives in a [`Primitive::Group`]
    /// that carries a [`GroupEffect::Blur`] of the given radius.
    ///
    /// The renderer renders the wrapped primitives to an offscreen scratch
    /// texture, applies a separable Gaussian blur, and composites the result
    /// back at the group's bounds. Sub-pixel radii (`< 0.5`) skip the wrap
    /// entirely and the closure runs as if it were called inline. Radii
    /// larger than [`GroupEffect::MAX_BLUR_RADIUS`] are clamped at render
    /// time.
    pub fn with_blur<F, R>(&mut self, radius: f32, f: F) -> R
    where
        F: FnOnce(&mut Self) -> R,
    {
        if !radius.is_finite() || radius < 0.5 {
            return f(self);
        }
        let radius = radius.min(GroupEffect::MAX_BLUR_RADIUS);
        let start = self.primitives.len();
        self.group_record_depth += 1;
        let result = f(self);
        self.group_record_depth -= 1;
        if start < self.primitives.len() {
            let children: Vec<Primitive> = self.primitives.drain(start..).collect();
            self.drain_primitive_metadata_from(start);
            self.add(Primitive::blur_group(children, radius));
        }
        result
    }

    /// Execute `f` and wrap the resulting primitives in a static-vector
    /// supersampling group. The renderer only uses the offscreen path when the
    /// display scale and target size match the supplied policy.
    pub fn with_vector_supersampling<F, R>(&mut self, policy: VectorSupersamplingPolicy, f: F) -> R
    where
        F: FnOnce(&mut Self) -> R,
    {
        let start = self.primitives.len();
        self.group_record_depth += 1;
        let result = f(self);
        self.group_record_depth -= 1;
        if start < self.primitives.len() {
            let children: Vec<Primitive> = self.primitives.drain(start..).collect();
            self.drain_primitive_metadata_from(start);
            self.add(Primitive::vector_supersample_group(children, policy));
        }
        result
    }

    /// Execute `f` and return the primitives it emitted, without committing
    /// them to the active output. The associated primitive IDs are also
    /// drained so they can be regenerated when the caller re-emits via
    /// [`Self::add`]. Used by modifiers that need to inspect their child's
    /// rendered shape — for example the universal `.shadow(...)` modifier
    /// routing rect / circle / text subtrees through specialized paths.
    pub fn record_to_buffer<F>(&mut self, f: F) -> Vec<Primitive>
    where
        F: FnOnce(&mut Self),
    {
        let start = self.primitives.len();
        self.group_record_depth += 1;
        f(self);
        self.group_record_depth -= 1;
        let drained: Vec<Primitive> = self.primitives.drain(start..).collect();
        self.drain_primitive_metadata_from(start);
        drained
    }

    /// Execute `f` and wrap the resulting primitives in a compositing
    /// group. The renderer flattens the subtree to an offscreen scratch
    /// texture before compositing back into the main pass — used so that
    /// `.opacity(0.5)` applied above a `.compositing_group()` modifies
    /// the flattened image rather than each child independently.
    pub fn with_compositing_group<F, R>(&mut self, f: F) -> R
    where
        F: FnOnce(&mut Self) -> R,
    {
        let start = self.primitives.len();
        self.group_record_depth += 1;
        let result = f(self);
        self.group_record_depth -= 1;
        if start < self.primitives.len() {
            let children: Vec<Primitive> = self.primitives.drain(start..).collect();
            self.drain_primitive_metadata_from(start);
            self.add(Primitive::compositing_group(children));
        }
        result
    }

    /// Execute `f` and wrap the resulting primitives in a
    /// [`GroupEffect::Shader`] group. The renderer renders the captured
    /// subtree into a scratch texture and runs the user fragment shader
    /// to composite it back into the main pass.
    ///
    /// `shader_id` must have been registered with
    /// [`ShaderFlavor::Effect`](crate::render::ShaderFlavor::Effect). If the
    /// closure emits no primitives, no shader group is added — matching
    /// the behaviour of `with_compositing_group`.
    pub fn with_shader_effect<F, R>(
        &mut self,
        shader_id: crate::render::ShaderId,
        uniforms: crate::render::ShaderUniforms,
        f: F,
    ) -> R
    where
        F: FnOnce(&mut Self) -> R,
    {
        let start = self.primitives.len();
        self.group_record_depth += 1;
        let result = f(self);
        self.group_record_depth -= 1;
        if start < self.primitives.len() {
            let children: Vec<Primitive> = self.primitives.drain(start..).collect();
            self.drain_primitive_metadata_from(start);
            self.add(Primitive::shader_effect_group(
                children, shader_id, uniforms,
            ));
        }
        result
    }

    /// Execute `mask` first to record the mask subtree's primitives,
    /// then `content` to record the masked content's primitives, and
    /// emit a single [`GroupEffect::Mask`] group containing both lists
    /// with the leading `mask_primitive_count` indicating where the
    /// mask ends and the content begins.
    ///
    /// At composite time the renderer is expected to render content to
    /// scratch A, mask to scratch B (alpha-only), then multiply alpha
    /// channels. v1 ships the API contract; the multiply-by-alpha
    /// shader lands as a future renderer phase.
    pub fn with_mask<M, F, R>(&mut self, mask: M, content: F) -> R
    where
        M: FnOnce(&mut Self),
        F: FnOnce(&mut Self) -> R,
    {
        let mask_start = self.primitives.len();
        self.group_record_depth += 1;
        mask(self);
        self.group_record_depth -= 1;
        let mask_primitives: Vec<Primitive> = self.primitives.drain(mask_start..).collect();
        self.drain_primitive_metadata_from(mask_start);

        let content_start = self.primitives.len();
        self.group_record_depth += 1;
        let result = content(self);
        self.group_record_depth -= 1;
        let content_primitives: Vec<Primitive> = self.primitives.drain(content_start..).collect();
        self.drain_primitive_metadata_from(content_start);

        if !mask_primitives.is_empty() && !content_primitives.is_empty() {
            self.add(Primitive::mask_group(mask_primitives, content_primitives));
        } else {
            // Either side is empty: a mask with no content draws
            // nothing; content with no mask is effectively empty
            // (alpha-multiply by a fully-transparent mask zeroes
            // everything). Mirror SwiftUI: emit no primitives.
        }
        result
    }

    /// Execute `f` and wrap the resulting primitives in a drawing
    /// group, computing a structural content hash from the produced
    /// primitives. The hash is plumbed to the renderer so a future
    /// LRU scratch-texture cache can serve identical subtrees from
    /// cached output without re-tessellating. v1 falls through to
    /// the same path as [`Self::with_compositing_group`].
    pub fn with_drawing_group<F, R>(&mut self, f: F) -> R
    where
        F: FnOnce(&mut Self) -> R,
    {
        let start = self.primitives.len();
        self.group_record_depth += 1;
        let result = f(self);
        self.group_record_depth -= 1;
        if start < self.primitives.len() {
            let children: Vec<Primitive> = self.primitives.drain(start..).collect();
            self.drain_primitive_metadata_from(start);
            let content_hash = super::super::primitives::structural_hash_primitives(&children);
            self.add(Primitive::drawing_group(children, content_hash));
        }
        result
    }

    // === Transform Stack Methods ===

    /// Push a transform onto the stack.
    ///
    /// The transform is composed with the current transform (new = current * transform).
    /// This means the new transform is applied in local space.
    pub fn push_transform(&mut self, transform: Transform2D) {
        self.transform_stack.push(self.current_transform);
        self.property_ref_stack.push(self.current_property_refs);
        let transform_node = self.property_trees.append_transform(
            self.current_property_refs.transform,
            transform,
            None,
        );
        self.current_transform = self.current_transform.then(&transform);
        self.current_property_refs.transform = transform_node;
        // See note in `push_clip` — defensive invalidation so a future
        // tree-aware `build_display_list` can't silently serve a stale
        // cache after a transform push.
        #[cfg(test)]
        {
            self.display_list_cache = OnceCell::new();
        }
    }

    /// Pop the most recent transform from the stack.
    pub fn pop_transform(&mut self) {
        if let Some(previous) = self.transform_stack.pop() {
            self.current_transform = previous;
            if let Some(previous_refs) = self.property_ref_stack.pop() {
                self.current_property_refs = previous_refs;
            }
        }
    }

    /// Execute a closure with a transform pushed, automatically popping after.
    #[inline]
    pub fn with_transform<F, R>(&mut self, transform: Transform2D, f: F) -> R
    where
        F: FnOnce(&mut Self) -> R,
    {
        self.push_transform(transform);
        let result = f(self);
        self.pop_transform();
        result
    }

    /// Get the current cumulative transform.
    #[inline]
    pub fn current_transform(&self) -> Transform2D {
        self.current_transform
    }

    /// Check if current transform is identity (optimization hint).
    #[inline]
    pub fn has_transform(&self) -> bool {
        !self.current_transform.is_identity()
    }

    /// Apply the current transform to a point.
    #[inline]
    pub fn transform_point(&self, point: Point) -> Point {
        if self.current_transform.is_identity() {
            point
        } else {
            self.current_transform.transform_point(point)
        }
    }

    /// Apply the current transform to a rectangle.
    #[inline]
    pub fn transform_rect(&self, rect: Rect) -> Rect {
        if self.current_transform.is_identity() {
            rect
        } else {
            self.current_transform.transform_rect(rect)
        }
    }

    pub(super) fn next_primitive_id(&mut self) -> PrimitiveId {
        let scope = self
            .primitive_scope_stack
            .last()
            .map_or(PrimitiveScope::Root, |state| state.scope);

        let local_key = if self.primitive_key_stack.is_empty() {
            if let Some(state) = self.primitive_scope_stack.last_mut() {
                let ordinal = state.next_ordinal;
                state.next_ordinal = state.next_ordinal.saturating_add(1);
                ordinal
            } else {
                let ordinal = self.root_primitive_ordinal;
                self.root_primitive_ordinal = self.root_primitive_ordinal.saturating_add(1);
                ordinal
            }
        } else {
            let last = self
                .primitive_key_stack
                .last_mut()
                .expect("primitive key stack should be non-empty");
            let ordinal = last.next_ordinal;
            last.next_ordinal = last.next_ordinal.saturating_add(1);
            self.local_primitive_key(ordinal)
        };
        PrimitiveId::new(scope, local_key)
    }

    fn local_primitive_key(&self, ordinal: u64) -> u64 {
        let mut key = PRIMITIVE_KEY_OFFSET;
        for segment in &self.primitive_key_stack {
            key = mix_primitive_key(key, segment.key);
        }
        mix_primitive_key(key, ordinal)
    }

    /// Clear all primitives and reset state.
    ///
    /// Tracks the previous frame's primitive count against a windowed
    /// high-water mark and reclaims excess capacity when usage stays below 25%
    /// of the buffer for a full window. The vector is **not** reset to zero —
    /// recent capacity is reused for the next frame, preserving the amortized
    /// growth that `Vec`'s doubling already provides.
    ///
    /// Before the primitive buffer is cleared, this walks the
    /// `Primitive::Group` subtree and reclaims each group's children
    /// `Vec<Primitive>` back into
    /// [`clip_scratch_pool`](Self::clip_scratch_pool) (up to
    /// [`CLIP_SCRATCH_POOL_CAP`](Self::CLIP_SCRATCH_POOL_CAP) entries) so
    /// the next frame's `pop_clip` calls can reuse the storage without
    /// allocating. Buffers above the cap are dropped normally.
    pub fn clear(&mut self) {
        let used = self.primitives.len();
        self.primitive_highwater = self.primitive_highwater.max(used);

        self.reclaim_group_scratch_buffers();
        self.primitives.clear();
        self.primitive_ids.clear();
        self.primitive_property_ref_overrides.clear();
        self.boundary_slices.clear();
        self.boundary_layers.clear();
        self.layer_tree_cache = OnceCell::new();
        #[cfg(test)]
        {
            self.display_list_cache = std::cell::OnceCell::new();
        }
        self.inside_repaint_boundary = false;
        self.clip_stack.clear();
        self.current_clip = None;
        self.cull_stats.reset();
        self.transform_stack.clear();
        self.current_transform = Transform2D::IDENTITY;
        self.property_trees.clear();
        self.property_ref_stack.clear();
        self.current_property_refs = PropertyNodeRefs::ROOT;
        self.environment_stack.clear();
        self.primitive_scope_stack.clear();
        self.primitive_key_stack.clear();
        self.root_primitive_ordinal = 0;

        self.shrink_window_frames = self.shrink_window_frames.saturating_sub(1);
        if self.shrink_window_frames == 0 {
            Self::shrink_buffer(
                &mut self.primitives,
                self.primitive_highwater,
                self.primitive_floor_capacity,
            );
            Self::shrink_buffer(
                &mut self.primitive_ids,
                self.primitive_highwater,
                self.primitive_floor_capacity,
            );
            // Same windowed policy as the primitive buffers — an
            // unconditional `shrink_to_fit` freed a Vec that refills to
            // ~one entry per clipped primitive every frame, paying the
            // full regrowth doubling chain next frame (caught by the
            // live alloc guard, audit E7). `primitive_highwater` is a
            // conservative proxy: overrides are at most one per
            // primitive.
            Self::shrink_buffer(
                &mut self.primitive_property_ref_overrides,
                self.primitive_highwater,
                0,
            );
            self.primitive_highwater = 0;
            self.shrink_window_frames = Self::SHRINK_WINDOW_FRAMES;
        }
    }

    /// Walk every `Primitive::Group` emitted in the current frame, take
    /// its children `Vec<Primitive>` out with [`std::mem::take`], clear
    /// it (drops any nested primitives — their child Vecs are reclaimed
    /// in the same pass), and push the empty buffer onto
    /// [`clip_scratch_pool`](RenderContext::clip_scratch_pool) up to
    /// [`CLIP_SCRATCH_POOL_CAP`](RenderContext::CLIP_SCRATCH_POOL_CAP)
    /// entries.
    ///
    /// The traversal is iterative on an explicit work stack so deeply
    /// nested groups (clip-inside-clip-inside-blur on a chart pane)
    /// can't blow the call stack. Every group is visited regardless of
    /// effect: `pop_clip`, `with_blur`, `with_compositing_group`, etc.
    /// all wrap drained ranges in the same `GroupPrimitive` shape, so
    /// the same buffer storage is recycled across all of them.
    ///
    /// The outer `self.primitives` Vec itself is **not** reclaimed —
    /// that's the per-frame primitive buffer, governed by the windowed
    /// `shrink_buffer` policy. Only nested `GroupPrimitive::primitives`
    /// buffers feed the pool.
    fn reclaim_group_scratch_buffers(&mut self) {
        if self.clip_scratch_pool.len() >= Self::CLIP_SCRATCH_POOL_CAP {
            return;
        }
        // Reuse the context-owned work stack (audit E7: a fresh
        // `Vec::with_capacity(8)` here cost one guaranteed allocation
        // per frame, defeating the pool's zero-alloc steady state).
        // The stack is empty between calls — only its capacity persists.
        let mut work: Vec<Vec<Primitive>> = std::mem::take(&mut self.reclaim_work_stack);
        debug_assert!(work.is_empty());
        // Seed with every top-level Group's children. We borrow
        // `self.primitives` mutably here; the outer buffer is left
        // untouched (only the Group husks inside it have their children
        // taken).
        for primitive in self.primitives.iter_mut() {
            if let Primitive::Group(group) = primitive {
                work.push(std::mem::take(&mut group.primitives));
            }
        }
        while let Some(mut batch) = work.pop() {
            for primitive in batch.iter_mut() {
                if let Primitive::Group(group) = primitive {
                    work.push(std::mem::take(&mut group.primitives));
                }
            }
            // Drop the leaf primitives (and any Group husks whose
            // children we already took out) but retain the buffer's
            // capacity, then push onto the pool.
            batch.clear();
            if self.clip_scratch_pool.len() < Self::CLIP_SCRATCH_POOL_CAP {
                self.clip_scratch_pool.push(batch);
            }
            // else: `batch` drops here, freeing the unused capacity.
        }
        // Hand the (drained) work stack back for the next frame.
        self.reclaim_work_stack = work;
    }

    /// Shrink the primitive buffer when its high-water usage in the previous
    /// window stayed below 25% of allocated capacity. Capacity is shrunk to
    /// twice the high-water — large enough to cover one extra frame of growth
    /// without re-allocation — and never below `floor_capacity`.
    fn shrink_buffer<T>(buffer: &mut Vec<T>, highwater: usize, floor_capacity: usize) {
        let capacity = buffer.capacity();
        if capacity == 0 {
            return;
        }
        let threshold = capacity / 4;
        if highwater >= threshold {
            return;
        }
        let target = highwater.saturating_mul(2).max(floor_capacity);
        if target < capacity {
            buffer.shrink_to(target);
        }
    }

    #[cfg(test)]
    pub(super) fn shrink_primitive_buffer(
        buffer: &mut Vec<Primitive>,
        highwater: usize,
        floor_capacity: usize,
    ) {
        Self::shrink_buffer(buffer, highwater, floor_capacity);
    }
}

fn mix_primitive_key(seed: u64, value: u64) -> u64 {
    (seed ^ value).wrapping_mul(PRIMITIVE_KEY_PRIME)
}
