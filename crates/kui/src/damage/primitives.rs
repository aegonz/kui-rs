use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

use crate::damage::{DamageRegion, FullDamageReason};
use crate::interaction::ElementId;
use crate::layout::{EdgeInsets, Rect, Size};
use crate::render::{
    BackdropBlurPrimitive, BoundarySlice, CirclePrimitive, GroupEffect, GroupPrimitive,
    LayerContent, LinePrimitive, PathPrimitive, Primitive, PrimitiveId, RecordedPrimitives,
    RectPrimitive, TextPrimitive,
};
use crate::style::{LineJoin, Stroke};
use crate::text::TextMeasurer;

const SDF_AA_OUTSET: f32 = 1.0;

/// Conservative primitive-list damage tracker.
///
/// It keeps the previous presented primitive list and returns the smallest safe
/// damage region it can prove. Unknown bounds fall back to full viewport
/// damage instead of risking stale retained pixels.
///
/// # Segmented diff
///
/// When a render frame produces [`BoundarySlice`] annotations (each
/// emitted by a `RepaintBoundary` element via
/// `RenderContext::with_repaint_boundary`), the tracker takes a
/// per-boundary path:
///
/// - For each current slice with `cache_hit = true` and a matching
///   slice in the previous consumed frame for the same boundary id, the
///   tracker first verifies byte identity. A verified hit contributes
///   zero damage; a producer-side hit whose bytes diverged (for example,
///   across a dropped re-capture frame) is diffed like a miss.
/// - For each current `cache_hit = false` slice, the slice's primitives
///   are diffed against the previous frame's slice for the same
///   boundary id. If no previous slice exists for that boundary, the
///   primitives are treated as appearing.
/// - Previous slices whose boundary id is not present in the current
///   frame's slices are treated as disappearing (damage = their old
///   primitive bounds).
/// - Primitives outside any slice ("tail") run the same flat diff
///   logic against the previous frame's tail.
///
/// This makes the per-frame damage diff scale with O(dirty primitives)
/// rather than O(all primitives), matching the architectural intent of
/// `RepaintBoundary`.
///
/// History maintenance follows the same principle (audit C-017): when
/// retained history is replaced after a diff, cache-hit slices that
/// verify byte-identical to their retained counterpart are moved into
/// the new history instead of deep-cloned from the current stream, so
/// a steady-state frame's history swap allocates only for the slices
/// (and tail) that actually changed.
#[derive(Clone, Default)]
pub struct PrimitiveDamageTracker {
    previous: Vec<TrackedPrimitive>,
    previous_slices: Vec<BoundarySlice>,
    has_previous: bool,
    text_measurer: Option<TextMeasurer>,
    /// Reusable buffers for [`expand_effect_dependencies`] (audit I3):
    /// the dependency list and the per-sweep damage snapshot both keep
    /// their capacity across frames, so the common no-expansion case
    /// allocates nothing at steady state.
    effect_scratch: EffectExpansionScratch,
    /// Double-buffer for [`Self::replace_tracked_reusing_hits`] (audit
    /// C-017): the next retained list is built here while the old one is
    /// still readable, then the two vectors swap roles so both keep
    /// their capacity across frames.
    previous_scratch: Vec<TrackedPrimitive>,
    /// Boundary ids whose slices were owned by the previous consumed
    /// frame's submitted layer tree. A mixed frame can also contain
    /// imperative boundary slices with no layer; retaining ownership
    /// separately keeps those slices on the primitive-diff path.
    previous_layer_boundaries: FxHashSet<ElementId>,
    /// Double-buffer for collecting the current frame's submitted layer
    /// ids without allocating after warm-up.
    layer_boundary_scratch: FxHashSet<ElementId>,
}

#[derive(Debug, Clone)]
struct TrackedPrimitive {
    id: PrimitiveId,
    primitive: Primitive,
}

impl PrimitiveDamageTracker {
    /// Create an empty primitive damage tracker.
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a tracker that can derive measured bounds for text primitives.
    #[inline]
    pub fn with_text_measurer(text_measurer: TextMeasurer) -> Self {
        Self {
            text_measurer: Some(text_measurer),
            ..Self::default()
        }
    }

    /// Diff `current` against the retained previous primitive list.
    #[inline]
    pub fn diff(&mut self, current: &[Primitive], viewport: Size) -> DamageRegion {
        self.diff_and_replace(current, viewport)
    }

    /// Diff `current` against the retained previous primitive list and store it.
    pub fn diff_and_replace(&mut self, current: &[Primitive], viewport: Size) -> DamageRegion {
        let ids: Vec<PrimitiveId> = (0..current.len())
            .map(|index| PrimitiveId::root(index as u64))
            .collect();
        self.diff_tracked_and_replace(current, &ids, &[], viewport)
    }

    /// Diff recorded primitives and store them as retained history.
    pub fn diff_recorded_and_replace(
        &mut self,
        current: RecordedPrimitives<'_>,
        viewport: Size,
    ) -> DamageRegion {
        self.diff_tracked_and_replace(
            current.primitives(),
            current.ids(),
            current.boundary_slices(),
            viewport,
        )
    }

    fn diff_tracked_and_replace(
        &mut self,
        current: &[Primitive],
        current_ids: &[PrimitiveId],
        slices: &[BoundarySlice],
        viewport: Size,
    ) -> DamageRegion {
        debug_assert_eq!(
            current.len(),
            current_ids.len(),
            "primitive ids must match primitive count"
        );
        let mut damage = DamageRegion::new();

        if !self.has_previous {
            if !current.is_empty() {
                damage.mark_full_with_reason(viewport, FullDamageReason::InitialFrame);
            }
            self.replace_tracked(current, current_ids);
            self.previous_slices.clear();
            self.previous_slices.extend_from_slice(slices);
            self.previous_layer_boundaries.clear();
            return damage;
        }

        if slices.is_empty() && self.previous_slices.is_empty() {
            self.diff_flat(current, current_ids, &mut damage, viewport);
        } else {
            self.diff_segmented(current, current_ids, slices, &mut damage, viewport, None);
        }

        self.replace_tracked_reusing_hits(current, current_ids, slices);
        self.previous_slices.clear();
        self.previous_slices.extend_from_slice(slices);
        self.previous_layer_boundaries.clear();
        damage.normalize_for_viewport(viewport);
        damage
    }

    fn diff_flat(
        &mut self,
        current: &[Primitive],
        current_ids: &[PrimitiveId],
        damage: &mut DamageRegion,
        viewport: Size,
    ) {
        let measurer = self.text_measurer.as_ref();
        let previous_by_id: FxHashMap<PrimitiveId, usize> = self
            .previous
            .iter()
            .enumerate()
            .map(|(index, tracked)| (tracked.id, index))
            .collect();
        let mut seen = FxHashSet::with_capacity_and_hasher(current_ids.len(), FxBuildHasher);

        for (id, current_primitive) in current_ids.iter().copied().zip(current) {
            seen.insert(id);
            if let Some(previous_index) = previous_by_id.get(&id).copied() {
                let previous = &self.previous[previous_index].primitive;
                if previous != current_primitive {
                    mark_primitive_change(damage, previous, current_primitive, viewport, measurer);
                }
            } else {
                mark_primitive_appearance(damage, current_primitive, viewport, measurer);
            }
        }

        for previous in &self.previous {
            if !seen.contains(&previous.id) {
                mark_primitive_appearance(damage, &previous.primitive, viewport, measurer);
            }
        }

        mark_reorder_damage(
            damage,
            &self.previous,
            current,
            current_ids,
            viewport,
            measurer,
        );

        expand_effect_dependencies(
            damage,
            self.previous.iter().map(|tracked| &tracked.primitive),
            current.iter(),
            viewport,
            measurer,
            &mut self.effect_scratch,
        );
    }

    fn diff_segmented(
        &mut self,
        current: &[Primitive],
        current_ids: &[PrimitiveId],
        slices: &[BoundarySlice],
        damage: &mut DamageRegion,
        viewport: Size,
        layer_ownership: Option<(&FxHashSet<ElementId>, &FxHashSet<ElementId>)>,
    ) {
        if self.try_diff_all_layer_owned(
            current,
            current_ids,
            slices,
            damage,
            viewport,
            layer_ownership,
        ) {
            return;
        }
        let measurer = self.text_measurer.as_ref();

        let prev_slice_by_boundary: FxHashMap<ElementId, &BoundarySlice> = self
            .previous_slices
            .iter()
            .map(|slice| (slice.boundary_id, slice))
            .collect();

        let mut current_seen_unlayered: FxHashSet<ElementId> =
            FxHashSet::with_capacity_and_hasher(slices.len(), FxBuildHasher);
        let mut consumed_prev_ranges: Vec<(usize, usize)> = self
            .previous_slices
            .iter()
            .map(|slice| (slice.start, slice.end))
            .collect();
        let mut consumed_curr_ranges: Vec<(usize, usize)> = slices
            .iter()
            .map(|slice| (slice.start, slice.end))
            .collect();

        for slice in slices {
            let current_is_layered = layer_ownership
                .is_some_and(|(current_layers, _)| current_layers.contains(&slice.boundary_id));
            if current_is_layered {
                // The layer differ owns this slice's current content.
                continue;
            }
            current_seen_unlayered.insert(slice.boundary_id);
            let curr_prims = &current[slice.start..slice.end];
            let curr_ids = &current_ids[slice.start..slice.end];

            if let Some(prev_slice) = prev_slice_by_boundary.get(&slice.boundary_id) {
                let previous_was_layered = layer_ownership.is_some_and(|(_, previous_layers)| {
                    previous_layers.contains(&slice.boundary_id)
                });
                if previous_was_layered {
                    // Ownership moved from the layer differ to the
                    // primitive tracker. The layer differ damages the old
                    // layer; mark this slice as newly appearing here.
                    for primitive in curr_prims {
                        mark_primitive_appearance(damage, primitive, viewport, measurer);
                    }
                    continue;
                }

                let prev_prims = &self.previous[prev_slice.start..prev_slice.end];
                if slice.cache_hit
                    && retained_slice_matches_current(&self.previous, prev_slice, current, slice)
                {
                    // Producer-side cache annotations are only a hint.
                    // Verify byte identity against the last frame this
                    // tracker actually consumed before skipping damage;
                    // a mailbox may have dropped an intervening re-capture.
                    continue;
                }
                diff_id_tagged(curr_prims, curr_ids, prev_prims, damage, viewport, measurer);
            } else {
                // Boundary appeared this frame; mark all current
                // primitives as newly visible.
                for primitive in curr_prims {
                    mark_primitive_appearance(damage, primitive, viewport, measurer);
                }
            }
        }

        // Boundaries that existed last frame but vanished this frame
        // contribute disappear damage for their old primitive bounds.
        for prev_slice in &self.previous_slices {
            let previous_was_layered = layer_ownership.is_some_and(|(_, previous_layers)| {
                previous_layers.contains(&prev_slice.boundary_id)
            });
            if !previous_was_layered && !current_seen_unlayered.contains(&prev_slice.boundary_id) {
                for tracked in &self.previous[prev_slice.start..prev_slice.end] {
                    mark_primitive_appearance(damage, &tracked.primitive, viewport, measurer);
                }
            }
        }

        // Diff primitives outside any slice ("tail"). Most boundary-
        // wrapped scenes have an empty tail and skip this entirely.
        if !consumed_curr_ranges.is_empty() || !consumed_prev_ranges.is_empty() {
            consumed_curr_ranges.sort_by_key(|(start, _)| *start);
            consumed_prev_ranges.sort_by_key(|(start, _)| *start);
        }
        self.diff_tail(
            current,
            current_ids,
            &consumed_curr_ranges,
            &consumed_prev_ranges,
            damage,
            viewport,
        );

        self.expand_segmented_effect_dependencies(current, damage, viewport);
    }

    /// Take the common element-boundary fast path when every annotated
    /// slice is represented in the submitted layer tree on both sides.
    /// Mixed imperative/layer frames return `false` and use the segmented
    /// primitive ownership path instead.
    fn try_diff_all_layer_owned(
        &mut self,
        current: &[Primitive],
        current_ids: &[PrimitiveId],
        slices: &[BoundarySlice],
        damage: &mut DamageRegion,
        viewport: Size,
        layer_ownership: Option<(&FxHashSet<ElementId>, &FxHashSet<ElementId>)>,
    ) -> bool {
        let Some((current_layers, previous_layers)) = layer_ownership else {
            return false;
        };
        if !slices
            .iter()
            .all(|slice| current_layers.contains(&slice.boundary_id))
            || !self
                .previous_slices
                .iter()
                .all(|slice| previous_layers.contains(&slice.boundary_id))
        {
            return false;
        }

        self.diff_layer_owned_tail(current, current_ids, slices, damage, viewport);
        self.expand_segmented_effect_dependencies(current, damage, viewport);
        true
    }

    fn expand_segmented_effect_dependencies(
        &mut self,
        current: &[Primitive],
        damage: &mut DamageRegion,
        viewport: Size,
    ) {
        // On the layer path `damage` already contains LayerTreeDiffer's
        // rects, so this runs the merged D6 effect-dependency fixpoint.
        expand_effect_dependencies(
            damage,
            self.previous.iter().map(|tracked| &tracked.primitive),
            current.iter(),
            viewport,
            self.text_measurer.as_ref(),
            &mut self.effect_scratch,
        );
    }

    fn diff_layer_owned_tail(
        &self,
        current: &[Primitive],
        current_ids: &[PrimitiveId],
        slices: &[BoundarySlice],
        damage: &mut DamageRegion,
        viewport: Size,
    ) {
        // Preserve the original tail-only fast path: the layer differ owns
        // all slice damage, and only primitives outside slices need the
        // primitive tracker. No per-slice hash maps are constructed.
        let mut consumed_curr_ranges: Vec<(usize, usize)> = slices
            .iter()
            .map(|slice| (slice.start, slice.end))
            .collect();
        let mut consumed_prev_ranges: Vec<(usize, usize)> = self
            .previous_slices
            .iter()
            .map(|slice| (slice.start, slice.end))
            .collect();
        consumed_curr_ranges.sort_by_key(|(start, _)| *start);
        consumed_prev_ranges.sort_by_key(|(start, _)| *start);
        self.diff_tail(
            current,
            current_ids,
            &consumed_curr_ranges,
            &consumed_prev_ranges,
            damage,
            viewport,
        );
    }

    fn diff_tail(
        &self,
        current: &[Primitive],
        current_ids: &[PrimitiveId],
        consumed_curr_ranges: &[(usize, usize)],
        consumed_prev_ranges: &[(usize, usize)],
        damage: &mut DamageRegion,
        viewport: Size,
    ) {
        let measurer = self.text_measurer.as_ref();
        let curr_tail = collect_tail_primitives(current, current_ids, consumed_curr_ranges);
        let prev_tail = collect_tail_tracked(&self.previous, consumed_prev_ranges);
        if curr_tail.is_empty() && prev_tail.is_empty() {
            return;
        }

        let prev_by_id: FxHashMap<PrimitiveId, usize> = prev_tail
            .iter()
            .enumerate()
            .map(|(index, (id, _))| (*id, index))
            .collect();
        let mut seen = FxHashSet::with_capacity_and_hasher(curr_tail.len(), FxBuildHasher);

        for (id, current_primitive) in &curr_tail {
            seen.insert(*id);
            if let Some(prev_index) = prev_by_id.get(id).copied() {
                let prev_primitive = prev_tail[prev_index].1;
                if prev_primitive != *current_primitive {
                    mark_primitive_change(
                        damage,
                        prev_primitive,
                        current_primitive,
                        viewport,
                        measurer,
                    );
                }
            } else {
                mark_primitive_appearance(damage, current_primitive, viewport, measurer);
            }
        }

        for (id, primitive) in &prev_tail {
            if !seen.contains(id) {
                mark_primitive_appearance(damage, primitive, viewport, measurer);
            }
        }
    }

    /// Diff ONLY the primitives outside any boundary slice (the "tail")
    /// against the previous frame's tail, then replace retained history —
    /// the layer-tree damage path's half of the segmented diff (audit D1).
    /// Equivalent to [`Self::diff_tail_with_layer_damage_and_replace`]
    /// with no layer-differ rects; the effect-dependency expansion still
    /// runs over the tail damage (audit D6).
    pub fn diff_tail_and_replace(
        &mut self,
        current: RecordedPrimitives<'_>,
        viewport: Size,
    ) -> DamageRegion {
        self.diff_tail_with_layer_damage_and_replace(current, &[], viewport)
    }

    /// Assemble one boundary-bearing frame's damage: seed with the layer
    /// differ's rects, diff the non-boundary tail, expand effect
    /// dependencies over the merged result, then replace retained
    /// history (audits D1 + D6).
    ///
    /// When at least one `RepaintBoundary` submits an `Arc<Layer>`, frame
    /// damage is derived from [`LayerTreeDiffer::diff`] — which only sees
    /// boundary-owned content. Primitives recorded outside every slice
    /// (live crosshair over a cached chart base, sibling chrome) are
    /// invisible to the layer differ, so the compositor calls this to run
    /// the same tail diff [`Self::diff_segmented`] performs, without
    /// re-diffing the boundary-owned spans the layer differ already
    /// covered. Text primitives keep the flat path's conservative
    /// fallback: unmeasurable text escalates to
    /// [`FullDamageReason::TextChanged`] full damage.
    ///
    /// `layer_damage_rects` (the rects [`LayerTreeDiffer::diff`] returned
    /// for this frame) are folded in BEFORE the expansion fixpoint runs:
    /// [`expand_effect_dependencies`] must see the frame's MERGED damage
    /// — a boundary drifting near a `BackdropBlur`'s sample bounds must
    /// force the blur's full sample region to re-render exactly like
    /// tail damage does, and the expansion needs the previous frame's
    /// primitive stream, which this call consumes when it replaces
    /// retained history. This mirrors the expansion the flat
    /// ([`Self::diff_flat`]) and segmented ([`Self::diff_segmented`])
    /// paths perform, with the same prev/current stream arguments.
    ///
    /// Replaces `previous` / `previous_slices` exactly like
    /// [`Self::diff_recorded_and_replace`] so a subsequent layer-less
    /// frame diffs against fresh data.
    pub fn diff_tail_with_layer_damage_and_replace(
        &mut self,
        current: RecordedPrimitives<'_>,
        layer_damage_rects: &[Rect],
        viewport: Size,
    ) -> DamageRegion {
        let primitives = current.primitives();
        let ids = current.ids();
        let slices = current.boundary_slices();
        debug_assert_eq!(
            primitives.len(),
            ids.len(),
            "primitive ids must match primitive count"
        );
        let mut damage = DamageRegion::new();
        for &rect in layer_damage_rects {
            damage.mark_rect(rect);
        }

        // The layer root contains only submitted boundary layers. A frame
        // may also have imperative `with_repaint_boundary` slices that do
        // not submit a layer; collect the actual ownership set so those
        // slices remain on the segmented primitive-diff path (audit F16).
        let mut current_layer_boundaries = std::mem::take(&mut self.layer_boundary_scratch);
        collect_layer_boundary_ids(current, &mut current_layer_boundaries);
        let mut previous_layer_boundaries = std::mem::take(&mut self.previous_layer_boundaries);

        if self.has_previous {
            self.diff_segmented(
                primitives,
                ids,
                slices,
                &mut damage,
                viewport,
                Some((&current_layer_boundaries, &previous_layer_boundaries)),
            );
        } else if !primitives.is_empty() {
            // No retained history: same conservative reseed as the flat
            // path's first frame.
            damage.mark_full_with_reason(viewport, FullDamageReason::InitialFrame);
        }

        self.replace_tracked_reusing_hits(primitives, ids, slices);
        self.previous_slices.clear();
        self.previous_slices.extend_from_slice(slices);
        self.previous_layer_boundaries = current_layer_boundaries;
        previous_layer_boundaries.clear();
        self.layer_boundary_scratch = previous_layer_boundaries;
        damage.normalize_for_viewport(viewport);
        damage
    }

    /// Replace retained primitive history without producing damage.
    #[inline]
    pub fn replace(&mut self, current: &[Primitive]) {
        let ids: Vec<PrimitiveId> = (0..current.len())
            .map(|index| PrimitiveId::root(index as u64))
            .collect();
        self.replace_tracked(current, &ids);
        self.previous_layer_boundaries.clear();
    }

    /// Replace retained recorded primitive history without producing damage.
    #[inline]
    pub fn replace_recorded(&mut self, current: RecordedPrimitives<'_>) {
        self.replace_tracked_reusing_hits(
            current.primitives(),
            current.ids(),
            current.boundary_slices(),
        );
        self.previous_slices.clear();
        self.previous_slices
            .extend_from_slice(current.boundary_slices());
        let mut next_layer_boundaries = std::mem::take(&mut self.layer_boundary_scratch);
        collect_layer_boundary_ids(current, &mut next_layer_boundaries);
        std::mem::swap(
            &mut self.previous_layer_boundaries,
            &mut next_layer_boundaries,
        );
        next_layer_boundaries.clear();
        self.layer_boundary_scratch = next_layer_boundaries;
    }

    fn replace_tracked(&mut self, current: &[Primitive], current_ids: &[PrimitiveId]) {
        self.previous.clear();
        self.previous.extend(
            current_ids
                .iter()
                .copied()
                .zip(current.iter().cloned())
                .map(|(id, primitive)| TrackedPrimitive { id, primitive }),
        );
        self.has_previous = true;
    }

    /// Replace retained history like [`Self::replace_tracked`], but move
    /// the retained primitives of verified byte-identical cache-hit
    /// boundary slices instead of deep-cloning them out of `current`
    /// (audit C-017: the history clone was O(all primitives) allocation
    /// work per presented frame even when every slice was a cache hit —
    /// recursive for `Group`/`Path` subtrees, i.e. every clipped range).
    ///
    /// Reuse is gated on an actual equality check against the retained
    /// slice, not on `cache_hit` alone: the scale/rotate replay arm
    /// emits delta-dependent bytes under a `cache_hit` annotation, and a
    /// re-capture inside a dropped (never-consumed) frame can leave the
    /// retained slice one capture generation behind the stream. The
    /// comparison allocates nothing and early-exits on the first
    /// mismatch, so a failed gate costs a prefix scan and falls back to
    /// cloning that slice — the retained state after this call is always
    /// exactly what [`Self::replace_tracked`] would have produced.
    fn replace_tracked_reusing_hits(
        &mut self,
        current: &[Primitive],
        current_ids: &[PrimitiveId],
        slices: &[BoundarySlice],
    ) {
        if !self.has_previous
            || slices.is_empty()
            || self.previous_slices.is_empty()
            || current_ids.len() != current.len()
        {
            self.replace_tracked(current, current_ids);
            return;
        }

        // (current start, current end, previous start) for every slice
        // that verified byte-identical to its retained counterpart.
        let mut reuse_plan: Vec<(usize, usize, usize)> = Vec::with_capacity(slices.len());
        for slice in slices {
            if !slice.cache_hit || slice.start >= slice.end || slice.end > current.len() {
                continue;
            }
            let Some(prev_slice) = self
                .previous_slices
                .iter()
                .find(|prev| prev.boundary_id == slice.boundary_id)
            else {
                continue;
            };
            if retained_slice_matches_current(&self.previous, prev_slice, current, slice) {
                reuse_plan.push((slice.start, slice.end, prev_slice.start));
            }
        }
        if reuse_plan.is_empty() {
            self.replace_tracked(current, current_ids);
            return;
        }
        reuse_plan.sort_unstable_by_key(|&(start, _, _)| start);

        let mut old = std::mem::take(&mut self.previous);
        let mut next = std::mem::take(&mut self.previous_scratch);
        next.clear();
        next.reserve(current.len());

        let clone_range = |next: &mut Vec<TrackedPrimitive>, range: std::ops::Range<usize>| {
            next.extend(
                current_ids[range.clone()]
                    .iter()
                    .copied()
                    .zip(current[range].iter().cloned())
                    .map(|(id, primitive)| TrackedPrimitive { id, primitive }),
            );
        };

        let mut cursor = 0usize;
        for (curr_start, curr_end, prev_start) in reuse_plan {
            debug_assert!(
                curr_start >= cursor,
                "boundary slices must not overlap: slice at {curr_start} vs cursor {cursor}"
            );
            if curr_start < cursor {
                continue;
            }
            clone_range(&mut next, cursor..curr_start);
            for offset in 0..(curr_end - curr_start) {
                let reused = std::mem::replace(
                    &mut old[prev_start + offset],
                    TrackedPrimitive {
                        id: PrimitiveId::root(0),
                        primitive: Primitive::filled_rect(
                            Rect::ZERO,
                            crate::style::Color::TRANSPARENT,
                        ),
                    },
                );
                next.push(TrackedPrimitive {
                    id: current_ids[curr_start + offset],
                    primitive: reused.primitive,
                });
            }
            cursor = curr_end;
        }
        clone_range(&mut next, cursor..current.len());

        old.clear();
        self.previous_scratch = old;
        self.previous = next;
        self.has_previous = true;
    }

    /// Clear retained primitive history.
    #[inline]
    pub fn clear(&mut self) {
        self.invalidate();
    }

    /// Invalidate retained primitive history.
    #[inline]
    pub fn invalidate(&mut self) {
        self.previous.clear();
        self.previous_slices.clear();
        self.previous_layer_boundaries.clear();
        self.has_previous = false;
    }
}

/// Collect the boundary ids actually represented by the frame's submitted
/// layer root. `RenderContext::build_layer_tree` constructs one root
/// `Container` whose direct children are the submitted boundary layers; an
/// imperative `with_repaint_boundary` slice has no child here.
fn collect_layer_boundary_ids(current: RecordedPrimitives<'_>, output: &mut FxHashSet<ElementId>) {
    output.clear();
    let Some(root) = current.layer_tree() else {
        return;
    };
    match &root.content {
        LayerContent::Container { children } => {
            output.extend(children.iter().map(|layer| layer.id));
        }
        // `RecordedPrimitives` normally carries the synthetic container
        // root, but accepting a direct layer keeps this helper conservative
        // for hand-built streams and future root elision.
        LayerContent::Picture { .. } | LayerContent::Effect { .. } => {
            output.insert(root.id);
        }
    }
}

/// Whether one producer-reported cache-hit slice is byte-identical to the
/// same boundary in the last frame the damage tracker actually consumed.
///
/// Producer cache state can advance across a frame the mailbox later drops,
/// so `cache_hit` alone is insufficient for a consumed-frame damage skip.
/// This comparison allocates nothing and exits on the first mismatch.
fn retained_slice_matches_current(
    previous: &[TrackedPrimitive],
    previous_slice: &BoundarySlice,
    current: &[Primitive],
    current_slice: &BoundarySlice,
) -> bool {
    if previous_slice.start >= previous_slice.end
        || previous_slice.end > previous.len()
        || current_slice.start >= current_slice.end
        || current_slice.end > current.len()
        || previous_slice.end - previous_slice.start != current_slice.end - current_slice.start
    {
        return false;
    }

    previous[previous_slice.start..previous_slice.end]
        .iter()
        .map(|tracked| &tracked.primitive)
        .eq(current[current_slice.start..current_slice.end].iter())
}

/// Run the per-primitive diff between two id-tagged slices (used for
/// cache-miss boundary slices in the segmented path). Mirrors the
/// per-id matching the flat path performs but scoped to one slice on
/// each side instead of the global previous / current lists.
fn diff_id_tagged(
    current: &[Primitive],
    current_ids: &[PrimitiveId],
    previous: &[TrackedPrimitive],
    damage: &mut DamageRegion,
    viewport: Size,
    text_measurer: Option<&TextMeasurer>,
) {
    debug_assert_eq!(
        current.len(),
        current_ids.len(),
        "slice ids must match slice primitive count"
    );

    let previous_by_id: FxHashMap<PrimitiveId, usize> = previous
        .iter()
        .enumerate()
        .map(|(index, tracked)| (tracked.id, index))
        .collect();
    let mut seen = FxHashSet::with_capacity_and_hasher(current_ids.len(), FxBuildHasher);

    for (id, current_primitive) in current_ids.iter().copied().zip(current) {
        seen.insert(id);
        if let Some(previous_index) = previous_by_id.get(&id).copied() {
            let previous = &previous[previous_index].primitive;
            if previous != current_primitive {
                mark_primitive_change(damage, previous, current_primitive, viewport, text_measurer);
            }
        } else {
            mark_primitive_appearance(damage, current_primitive, viewport, text_measurer);
        }
    }

    for tracked in previous {
        if !seen.contains(&tracked.id) {
            mark_primitive_appearance(damage, &tracked.primitive, viewport, text_measurer);
        }
    }

    mark_reorder_damage(
        damage,
        previous,
        current,
        current_ids,
        viewport,
        text_measurer,
    );
}

/// Collect `(id, &primitive)` pairs for indices outside `skip_ranges`.
/// `skip_ranges` must be sorted by `start` and non-overlapping.
fn collect_tail_primitives<'a>(
    primitives: &'a [Primitive],
    ids: &'a [PrimitiveId],
    skip_ranges: &[(usize, usize)],
) -> Vec<(PrimitiveId, &'a Primitive)> {
    let total = primitives.len();
    let estimate = total.saturating_sub(skip_ranges.iter().map(|(s, e)| e - s).sum::<usize>());
    let mut tail = Vec::with_capacity(estimate);
    let mut cursor = 0;
    for (start, end) in skip_ranges {
        if *start > cursor {
            tail.extend(
                ids[cursor..*start]
                    .iter()
                    .copied()
                    .zip(primitives[cursor..*start].iter()),
            );
        }
        cursor = *end;
    }
    if cursor < total {
        tail.extend(
            ids[cursor..total]
                .iter()
                .copied()
                .zip(primitives[cursor..total].iter()),
        );
    }
    tail
}

/// Collect `(id, &primitive)` pairs from a previous-frame
/// `TrackedPrimitive` list, skipping indices inside `skip_ranges`.
fn collect_tail_tracked<'a>(
    tracked: &'a [TrackedPrimitive],
    skip_ranges: &[(usize, usize)],
) -> Vec<(PrimitiveId, &'a Primitive)> {
    let total = tracked.len();
    let estimate = total.saturating_sub(skip_ranges.iter().map(|(s, e)| e - s).sum::<usize>());
    let mut tail = Vec::with_capacity(estimate);
    let mut cursor = 0;
    for (start, end) in skip_ranges {
        if *start > cursor {
            tail.extend(tracked[cursor..*start].iter().map(|t| (t.id, &t.primitive)));
        }
        cursor = *end;
    }
    if cursor < total {
        tail.extend(tracked[cursor..total].iter().map(|t| (t.id, &t.primitive)));
    }
    tail
}

fn mark_primitive_change(
    damage: &mut DamageRegion,
    previous: &Primitive,
    current: &Primitive,
    viewport: Size,
    text_measurer: Option<&TextMeasurer>,
) {
    match (
        primitive_damage_bounds(previous, text_measurer),
        primitive_damage_bounds(current, text_measurer),
    ) {
        (
            PrimitiveDamageBounds::Bounds(previous_bounds),
            PrimitiveDamageBounds::Bounds(current_bounds),
        ) => {
            damage.mark_rect(previous_bounds);
            damage.mark_rect(current_bounds);
        }
        (PrimitiveDamageBounds::Empty, PrimitiveDamageBounds::Bounds(bounds))
        | (PrimitiveDamageBounds::Bounds(bounds), PrimitiveDamageBounds::Empty) => {
            damage.mark_rect(bounds);
        }
        (PrimitiveDamageBounds::Empty, PrimitiveDamageBounds::Empty) => {}
        (PrimitiveDamageBounds::Full(reason), _) | (_, PrimitiveDamageBounds::Full(reason)) => {
            damage.mark_full_with_reason(viewport, reason);
        }
    }
}

fn mark_primitive_appearance(
    damage: &mut DamageRegion,
    primitive: &Primitive,
    viewport: Size,
    text_measurer: Option<&TextMeasurer>,
) {
    match primitive_damage_bounds(primitive, text_measurer) {
        PrimitiveDamageBounds::Bounds(bounds) => damage.mark_rect(bounds),
        PrimitiveDamageBounds::Empty => {}
        PrimitiveDamageBounds::Full(reason) => damage.mark_full_with_reason(viewport, reason),
    }
}

fn mark_reorder_damage(
    damage: &mut DamageRegion,
    previous: &[TrackedPrimitive],
    current: &[Primitive],
    current_ids: &[PrimitiveId],
    viewport: Size,
    text_measurer: Option<&TextMeasurer>,
) {
    if previous.is_empty() || current.is_empty() || damage.is_full_damage() {
        return;
    }

    let current_by_id: FxHashMap<PrimitiveId, usize> = current_ids
        .iter()
        .copied()
        .enumerate()
        .map(|(index, id)| (id, index))
        .collect();
    let mut previous_common = Vec::new();
    for tracked in previous {
        if current_by_id.contains_key(&tracked.id) {
            previous_common.push(tracked.id);
        }
    }
    let previous_id_set: FxHashSet<PrimitiveId> = previous_common.iter().copied().collect();
    let current_common: Vec<PrimitiveId> = current_ids
        .iter()
        .copied()
        .filter(|id| previous_id_set.contains(id))
        .collect();

    if previous_common == current_common {
        return;
    }

    let previous_index_by_id: FxHashMap<PrimitiveId, usize> = previous
        .iter()
        .enumerate()
        .map(|(index, tracked)| (tracked.id, index))
        .collect();
    let mut affected = FxHashSet::default();
    for (previous_id, current_id) in previous_common.iter().zip(&current_common) {
        if previous_id != current_id {
            affected.insert(*previous_id);
            affected.insert(*current_id);
        }
    }

    let mut bounds = Vec::new();
    let mut order_sensitive = false;
    for id in affected {
        let mut combined_bounds: Option<Rect> = None;
        if let Some(previous_index) = previous_index_by_id.get(&id).copied() {
            let primitive = &previous[previous_index].primitive;
            collect_reorder_bounds(
                &mut combined_bounds,
                &mut order_sensitive,
                primitive,
                viewport,
                text_measurer,
                damage,
            );
        }
        if let Some(current_index) = current_by_id.get(&id).copied() {
            collect_reorder_bounds(
                &mut combined_bounds,
                &mut order_sensitive,
                &current[current_index],
                viewport,
                text_measurer,
                damage,
            );
        }
        if damage.is_full_damage() {
            return;
        }
        if let Some(bounds_for_id) = combined_bounds {
            bounds.push(bounds_for_id);
        }
    }

    if bounds_overlap(&bounds) || order_sensitive {
        for rect in bounds {
            damage.mark_rect(rect);
        }
    }
}

fn collect_reorder_bounds(
    combined_bounds: &mut Option<Rect>,
    order_sensitive: &mut bool,
    primitive: &Primitive,
    viewport: Size,
    text_measurer: Option<&TextMeasurer>,
    damage: &mut DamageRegion,
) {
    *order_sensitive |= primitive_requires_order_damage(primitive);
    match primitive_damage_bounds(primitive, text_measurer) {
        PrimitiveDamageBounds::Bounds(rect) => {
            *combined_bounds =
                Some((*combined_bounds).map_or(rect, |current| current.union(&rect)));
        }
        PrimitiveDamageBounds::Empty => {}
        PrimitiveDamageBounds::Full(reason) => damage.mark_full_with_reason(viewport, reason),
    }
}

fn bounds_overlap(bounds: &[Rect]) -> bool {
    for (index, rect) in bounds.iter().enumerate() {
        if bounds[index + 1..]
            .iter()
            .any(|other| rect.intersects(other))
        {
            return true;
        }
    }
    false
}

fn primitive_requires_order_damage(primitive: &Primitive) -> bool {
    match primitive {
        Primitive::Group(group) => {
            group.effect.is_some() || group.primitives.iter().any(primitive_requires_order_damage)
        }
        Primitive::Shadow(_)
        | Primitive::Image(_)
        | Primitive::StaticGraphic(_)
        | Primitive::BackdropBlur(_)
        | Primitive::Shader(_) => true,
        Primitive::Rect(_)
        | Primitive::Circle(_)
        | Primitive::Line(_)
        | Primitive::Text(_)
        | Primitive::Path(_) => false,
    }
}

/// What `primitive` damages, for the A5 oracle's check that a frame's
/// damage covers every primitive that changed (test-only).
#[cfg(feature = "incremental-oracle")]
pub(crate) fn oracle_primitive_damage(
    primitive: &Primitive,
    text_measurer: Option<&TextMeasurer>,
) -> crate::incremental_oracle::PrimitiveDamage {
    use crate::incremental_oracle::PrimitiveDamage;
    match primitive_damage_bounds(primitive, text_measurer) {
        PrimitiveDamageBounds::Empty => PrimitiveDamage::Nothing,
        PrimitiveDamageBounds::Bounds(bounds) => PrimitiveDamage::Rect(bounds),
        PrimitiveDamageBounds::Full(_) => PrimitiveDamage::Full,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PrimitiveDamageBounds {
    Empty,
    Bounds(Rect),
    Full(FullDamageReason),
}

fn primitive_damage_bounds(
    primitive: &Primitive,
    text_measurer: Option<&TextMeasurer>,
) -> PrimitiveDamageBounds {
    match primitive {
        Primitive::Rect(rect) => rect_damage_bounds(rect)
            .map_or(PrimitiveDamageBounds::Empty, PrimitiveDamageBounds::Bounds),
        Primitive::Circle(circle) => {
            if circle.is_visible() {
                PrimitiveDamageBounds::Bounds(circle_damage_bounds(circle))
            } else {
                PrimitiveDamageBounds::Empty
            }
        }
        Primitive::Line(line) => {
            if line.is_visible() {
                PrimitiveDamageBounds::Bounds(line_damage_bounds(line))
            } else {
                PrimitiveDamageBounds::Empty
            }
        }
        Primitive::Text(text) => text_damage_bounds(text, text_measurer).map_or_else(
            || {
                if text.is_empty() || text.style.color.is_transparent() {
                    PrimitiveDamageBounds::Empty
                } else {
                    PrimitiveDamageBounds::Full(FullDamageReason::TextChanged)
                }
            },
            PrimitiveDamageBounds::Bounds,
        ),
        Primitive::Path(path) => {
            if !path.is_visible() {
                PrimitiveDamageBounds::Empty
            } else {
                path_damage_bounds(path).map_or(
                    PrimitiveDamageBounds::Full(FullDamageReason::UnknownPrimitiveBounds),
                    PrimitiveDamageBounds::Bounds,
                )
            }
        }
        Primitive::Group(group) => group_damage_bounds(group, text_measurer),
        Primitive::Shadow(shadow) => {
            if shadow.is_visible() {
                PrimitiveDamageBounds::Bounds(
                    shadow
                        .visual_bounds()
                        .outset(EdgeInsets::all(SDF_AA_OUTSET)),
                )
            } else {
                PrimitiveDamageBounds::Empty
            }
        }
        Primitive::Image(image) => {
            if image.is_visible() {
                PrimitiveDamageBounds::Bounds(image.damage_bounds())
            } else {
                PrimitiveDamageBounds::Empty
            }
        }
        Primitive::StaticGraphic(graphic) => {
            if graphic.is_visible() {
                // C1 Phase 5(StaticGraphic): bounds are local; resolve
                // to world before outsetting by the sampling-pad.
                PrimitiveDamageBounds::Bounds(graphic.world_bounds().outset(EdgeInsets::all(1.0)))
            } else {
                PrimitiveDamageBounds::Empty
            }
        }
        Primitive::BackdropBlur(blur) => {
            if blur.is_visible() {
                PrimitiveDamageBounds::Bounds(backdrop_dest_damage_bounds(blur))
            } else {
                PrimitiveDamageBounds::Empty
            }
        }
        Primitive::Shader(shader) => {
            if shader.bounds.size.width > 0.0 && shader.bounds.size.height > 0.0 {
                // C1 Phase 5(Shader): bounds are local; resolve to world
                // before reporting damage.
                PrimitiveDamageBounds::Bounds(shader.world_bounds())
            } else {
                PrimitiveDamageBounds::Empty
            }
        }
    }
}

fn rect_damage_bounds(rect: &RectPrimitive) -> Option<Rect> {
    // C1 Phase 1+2 migration: RectPrimitive stores `bounds` in LOCAL
    // space and `transform` separately. Damage operates in WORLD space
    // (the damage region is consumed by the renderer's scissor stage
    // which thinks in screen coordinates), so we must apply the
    // transform here. Reading `.bounds` directly was a missed
    // migration site — pre-fix, color-only changes on transformed
    // rects damaged the top-left (0, 0) corner instead of the rect's
    // actual screen position, producing partial repaints.
    let mut bounds = rect.world_bounds();
    if let Some(stroke) = rect.stroke
        && !stroke.is_none()
    {
        bounds = bounds.outset(EdgeInsets::all(stroke.width.max(0.0) / 2.0));
    }

    let needs_aa_outset = rect.corner_radii != crate::layout::CornerRadii::ZERO;
    if needs_aa_outset {
        bounds = bounds.outset(EdgeInsets::all(SDF_AA_OUTSET));
    }

    rect.is_visible().then_some(bounds)
}

fn circle_damage_bounds(circle: &CirclePrimitive) -> Rect {
    circle
        .bounds()
        .outset(EdgeInsets::all(stroke_outset(circle.stroke.as_ref())))
}

fn line_damage_bounds(line: &LinePrimitive) -> Rect {
    // C1 Phase 5 migration: `LinePrimitive` stores `start` / `end` in
    // LOCAL space and `transform` separately. Damage operates in WORLD
    // space, so resolve via `world_start()` / `world_end()` before
    // outsetting by the stroke width. Reading `.start` / `.end` directly
    // would damage the wrong region for transformed lines — the same bug
    // class that the Rect migration's `rect.bounds` miss surfaced in the
    // client-app scrub widget (commit `cd8230fa`).
    Rect::from_points(line.world_start(), line.world_end())
        .outset(EdgeInsets::all(stroke_outset(Some(&line.stroke))))
}

fn path_damage_bounds(path: &PathPrimitive) -> Option<Rect> {
    // C1 Phase 5(Path): bounds() computes the LOCAL aabb; resolve to
    // world via the per-primitive transform before outsetting by the
    // stroke. world_bounds() applies the transform.
    path.world_bounds()
        .map(|bounds| bounds.outset(EdgeInsets::all(stroke_outset(path.stroke.as_ref()))))
}

/// Measured world-space damage bounds for a text primitive: local
/// measure via the shaped-text cache, visual bounds transformed to world,
/// outset by the scaled line box. `None` when the text is invisible
/// (empty / transparent) or cannot be measured (no measurer, degenerate
/// measure) — flat-diff callers escalate the visible-but-unmeasurable
/// case to [`FullDamageReason::TextChanged`]; the repaint-boundary
/// paint_bounds fold (audit D3) substitutes a conservative
/// effectively-unbounded rect that viewport normalization clamps.
pub(crate) fn text_damage_bounds(
    text: &TextPrimitive,
    text_measurer: Option<&TextMeasurer>,
) -> Option<Rect> {
    if text.is_empty() || text.style.color.is_transparent() {
        return None;
    }

    // C1 Phase 5(Text): the primitive stores `style` + `max_width` in LOCAL
    // CSS points. Measure in local space, compute visual bounds in local
    // space, then transform to world. The outset (text_damage_outset) is
    // scaled by transform.scale_factor() so the world-space outset matches
    // the screen extent.
    //
    // This measure looks up the shared shaped-text cache with the
    // `TextKey` scheme layout and render use. Its width is the laid-out
    // bounds width, not layout's constraint; a label that fits is served
    // from its one `Unbounded` entry, so steady frames shape nothing here.
    let measured = text_measurer?.measure(&text.content, &text.style, text.max_width);
    if measured.width <= 0.0 || measured.height <= 0.0 {
        return None;
    }

    let world_visual = text.world_visual_bounds_for_size(measured);
    let outset = text_damage_outset(text) * text.transform.scale_factor();
    Some(world_visual.outset(EdgeInsets::all(outset)))
}

fn text_damage_outset(text: &TextPrimitive) -> f32 {
    (text.style.font_size * text.style.shape.line_height.max(1.0))
        .ceil()
        .max(SDF_AA_OUTSET)
}

fn group_damage_bounds(
    group: &GroupPrimitive,
    text_measurer: Option<&TextMeasurer>,
) -> PrimitiveDamageBounds {
    let mut combined: Option<Rect> = None;
    for primitive in &group.primitives {
        match primitive_damage_bounds(primitive, text_measurer) {
            PrimitiveDamageBounds::Bounds(bounds) => {
                combined = Some(match combined {
                    Some(current) => current.union(&bounds),
                    None => bounds,
                });
            }
            PrimitiveDamageBounds::Empty => {}
            PrimitiveDamageBounds::Full(reason) => return PrimitiveDamageBounds::Full(reason),
        }
    }

    let Some(mut bounds) = combined else {
        return PrimitiveDamageBounds::Empty;
    };
    if let Some(clip) = group.clip {
        let Some(clipped) = bounds.intersection(&clip) else {
            return PrimitiveDamageBounds::Empty;
        };
        bounds = clipped;
    }
    PrimitiveDamageBounds::Bounds(match &group.effect {
        Some(effect) => bounds.outset(EdgeInsets::all(effect.padding().max(SDF_AA_OUTSET))),
        None => bounds,
    })
}

fn backdrop_dest_damage_bounds(blur: &BackdropBlurPrimitive) -> Rect {
    // C1 Phase 5 migration: BackdropBlurPrimitive stores `bounds` in
    // local space and `transform` separately. Damage runs in world
    // space, so resolve before outsetting.
    blur.world_bounds().outset(EdgeInsets::all(SDF_AA_OUTSET))
}

fn backdrop_sample_bounds(blur: &BackdropBlurPrimitive) -> Rect {
    // Same migration: world bounds outset by the sample padding (which
    // matches the GPU-side source-copy padding in tessellate_backdrop_blur).
    blur.world_bounds()
        .outset(EdgeInsets::all(blur.radius.ceil().max(SDF_AA_OUTSET)))
}

fn stroke_outset(stroke: Option<&Stroke>) -> f32 {
    let Some(stroke) = stroke else {
        return SDF_AA_OUTSET;
    };
    if stroke.is_none() {
        return SDF_AA_OUTSET;
    }

    let join_outset = if matches!(stroke.line_join, LineJoin::Miter | LineJoin::MiterClip) {
        stroke.width * stroke.miter_limit.max(1.0) / 2.0
    } else {
        stroke.width / 2.0
    };
    join_outset.max(stroke.width / 2.0) + SDF_AA_OUTSET
}

/// Reusable buffers for [`expand_effect_dependencies`] (audit I3).
///
/// The fixpoint used to allocate a fresh `Vec` for the collected
/// dependencies on every call and re-clone every damage rect at the top
/// of every sweep. Both now live here, owned by the tracker, so their
/// capacity persists across frames: the common no-expansion case (no
/// effects on screen, or damage that misses every sample region) is
/// allocation-free at steady state — pinned by
/// `effect_expansion_no_op_is_allocation_free_at_steady_state`.
#[derive(Clone, Default)]
struct EffectExpansionScratch {
    effects: Vec<EffectDependency>,
    damage_snapshot: Vec<Rect>,
}

fn expand_effect_dependencies<'a>(
    damage: &mut DamageRegion,
    previous: impl IntoIterator<Item = &'a Primitive>,
    current: impl IntoIterator<Item = &'a Primitive>,
    viewport: Size,
    text_measurer: Option<&TextMeasurer>,
    scratch: &mut EffectExpansionScratch,
) {
    if damage.is_empty() || damage.is_full_damage() {
        return;
    }

    let EffectExpansionScratch {
        effects,
        damage_snapshot,
    } = scratch;
    effects.clear();
    collect_effect_dependencies(previous, effects, text_measurer);
    collect_effect_dependencies(current, effects, text_measurer);
    if effects.is_empty() {
        return;
    }

    // Snapshot the damage rects once, and re-snapshot only after a sweep
    // that actually expanded (audit I3) — each sweep still evaluates
    // every dependency against the damage state at sweep start, exactly
    // as the old per-iteration clone did, but into a reused buffer.
    damage_snapshot.clear();
    damage_snapshot.extend_from_slice(damage.rects());

    let mut expanded = true;
    while expanded {
        expanded = false;

        for dependency in &*effects {
            let intersects_sample = damage_snapshot
                .iter()
                .any(|rect| rect.intersects(&dependency.sample_bounds));
            if !intersects_sample {
                continue;
            }
            // Effects that read from the retained framebuffer (BackdropBlur)
            // must have the entire `sample_bounds` redrawn this frame:
            // otherwise the source copy mixes fresh pixels in the original
            // damage rect with stale pixels from the previous frame's blur
            // output, and re-blurring that mix amplifies the leaked output
            // each frame the cursor moves nearby. Effects whose source is
            // their own children rendered into a scratch (group blur,
            // vector supersample) are not exposed to retained-framebuffer
            // staleness and only need the output region marked.
            let region_to_mark = if dependency.requires_clean_source {
                dependency.sample_bounds
            } else {
                dependency.output_bounds
            };
            if !damage
                .rects()
                .iter()
                .any(|rect| rect.contains_rect(&region_to_mark))
            {
                damage.mark_rect(region_to_mark);
                expanded = true;
            }
        }

        if damage.is_full_damage() {
            damage.mark_full_with_reason(viewport, FullDamageReason::UnknownPrimitiveBounds);
            break;
        }

        if expanded {
            damage_snapshot.clear();
            damage_snapshot.extend_from_slice(damage.rects());
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct EffectDependency {
    sample_bounds: Rect,
    output_bounds: Rect,
    /// When true, the effect's source is the retained framebuffer (e.g.
    /// `BackdropBlur::copy_texture_to_texture`). The whole `sample_bounds`
    /// must be re-rendered this frame so the source copy reads only fresh
    /// pixels. When false, the source is rendered into a scratch from this
    /// frame's child primitives (group effects), and only `output_bounds`
    /// needs to be in damage.
    requires_clean_source: bool,
}

fn collect_effect_dependencies<'a>(
    primitives: impl IntoIterator<Item = &'a Primitive>,
    effects: &mut Vec<EffectDependency>,
    text_measurer: Option<&TextMeasurer>,
) {
    for primitive in primitives {
        match primitive {
            Primitive::BackdropBlur(blur) => {
                effects.push(EffectDependency {
                    sample_bounds: backdrop_sample_bounds(blur),
                    output_bounds: backdrop_dest_damage_bounds(blur),
                    requires_clean_source: true,
                });
            }
            Primitive::Group(group) => {
                if let Some(GroupEffect::Blur(radius)) = group.effect
                    && let PrimitiveDamageBounds::Bounds(bounds) =
                        group_damage_bounds(group, text_measurer)
                {
                    let output_bounds =
                        bounds.outset(EdgeInsets::all(radius.ceil().max(SDF_AA_OUTSET)));
                    effects.push(EffectDependency {
                        sample_bounds: bounds,
                        output_bounds,
                        requires_clean_source: false,
                    });
                }
                if let Some(GroupEffect::VectorSupersample(_)) = group.effect
                    && let PrimitiveDamageBounds::Bounds(bounds) =
                        group_damage_bounds(group, text_measurer)
                {
                    effects.push(EffectDependency {
                        sample_bounds: bounds,
                        output_bounds: bounds,
                        requires_clean_source: false,
                    });
                }
                collect_effect_dependencies(&group.primitives, effects, text_measurer);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
