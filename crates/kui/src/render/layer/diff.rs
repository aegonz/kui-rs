//! Layer-tree damage diff (Flutter `flow::DiffContext` parallel).
//!
//! Walks current vs previous `Arc<Layer>` trees and emits damage rects
//! sized to *what changed*, not to the primitive count. The
//! `Arc::ptr_eq` fast path means a clean subtree (cached `RepaintBoundary`)
//! contributes zero recursion and zero damage — the cornerstone of the
//! Phase 3 win over the flat primitive diff.

use std::sync::Arc;

use rustc_hash::FxHashMap;

use crate::interaction::ElementId;
use crate::layout::Rect;

use super::{Layer, LayerContent, LayerProperties};

/// Per-diff counters for tests and (eventually) telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LayerDiffStats {
    /// Number of `(prev, curr)` pairs where the differ recursed into
    /// the subtree (i.e. `Arc::ptr_eq` did NOT short-circuit). Lower is
    /// better — a ptr_eq hit at the root means this stays at 0.
    pub recursions: u32,
    /// Number of layer subtrees skipped because `Arc::ptr_eq` matched.
    /// Higher is better.
    pub ptr_eq_hits: u32,
    /// Number of damage rects emitted.
    pub damage_rects: u32,
    /// Pairs where content arcs were pointer-equal but only the world
    /// transform changed. Future ADR-003 work can turn this into a
    /// composite-only damage signal (no re-tessellation).
    pub transform_only_hits: u32,
    /// Pairs where content arcs were pointer-equal but only the clip
    /// changed.
    pub clip_only_hits: u32,
    /// Pairs where content arcs were pointer-equal but only the effect
    /// (opacity) changed.
    pub effect_only_hits: u32,
    /// Pairs where content arcs were pointer-equal but only the scroll
    /// offset / viewport / content bounds changed.
    pub scroll_only_hits: u32,
    /// Pairs where content arcs were pointer-equal but more than one
    /// property changed in a single frame. Reported separately so a
    /// single-property fast path can elide them when it lands.
    pub property_mixed_hits: u32,
}

/// Classification of a [`LayerProperties`] difference.
///
/// Returned by [`classify_property_diff`] when two layers share content
/// arcs but have different resolved property snapshots. Used by the
/// differ to bump the right [`LayerDiffStats`] counter and (eventually)
/// to dispatch composite-only damage paths for single-axis changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyOnlyChange {
    /// Only the world transform changed.
    TransformOnly,
    /// Only the world clip changed.
    ClipOnly,
    /// Only the cumulative opacity changed.
    EffectOnly,
    /// Only the scroll offset changed.
    ScrollOnly,
    /// More than one property changed in this frame.
    Mixed,
}

/// Classify a property-snapshot difference. Returns `None` when the
/// snapshots are equal.
#[must_use]
pub fn classify_property_diff(
    prev: &LayerProperties,
    curr: &LayerProperties,
) -> Option<PropertyOnlyChange> {
    let transform = prev.world_transform != curr.world_transform;
    let clip = prev.world_clip != curr.world_clip;
    let effect = prev.opacity != curr.opacity;
    let scroll = prev.scroll_offset != curr.scroll_offset;
    let count = u8::from(transform) + u8::from(clip) + u8::from(effect) + u8::from(scroll);
    match count {
        0 => None,
        1 if transform => Some(PropertyOnlyChange::TransformOnly),
        1 if clip => Some(PropertyOnlyChange::ClipOnly),
        1 if effect => Some(PropertyOnlyChange::EffectOnly),
        1 if scroll => Some(PropertyOnlyChange::ScrollOnly),
        _ => Some(PropertyOnlyChange::Mixed),
    }
}

/// Damage differ over retained layer trees.
///
/// One instance lives per surface (or per top-level window). `diff` is
/// called once per frame; the differ remembers the previous frame's
/// root for `Arc::ptr_eq` comparisons on the next call.
#[derive(Debug, Default)]
pub struct LayerTreeDiffer {
    previous: Option<Arc<Layer>>,
    last_stats: LayerDiffStats,
}

impl LayerTreeDiffer {
    /// Create a fresh differ with no previous frame.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            previous: None,
            last_stats: LayerDiffStats {
                recursions: 0,
                ptr_eq_hits: 0,
                damage_rects: 0,
                transform_only_hits: 0,
                clip_only_hits: 0,
                effect_only_hits: 0,
                scroll_only_hits: 0,
                property_mixed_hits: 0,
            },
        }
    }

    /// Run the diff against the current root layer. Returns the set of
    /// damage rectangles for this frame and stores `current` as the new
    /// `previous` for the next call.
    pub fn diff(&mut self, current: &Arc<Layer>) -> Vec<Rect> {
        let mut stats = LayerDiffStats::default();
        let mut damage = Vec::new();
        if let Some(prev) = self.previous.take() {
            diff_layers(&prev, current, &mut damage, &mut stats);
        } else {
            // First frame: everything new = full root bounds.
            damage.push(current.paint_bounds);
            stats.damage_rects = 1;
        }
        self.last_stats = stats;
        self.previous = Some(Arc::clone(current));
        // Full per-frame damage telemetry: ptr_eq_hits = reused (clean)
        // subtrees, recursions = walked pairs, damage_rects = emitted
        // dirty regions, plus the property-only-change breakdown the
        // future composite-only path keys off.
        damage
    }

    /// Stats from the most recent `diff` call.
    #[cfg(test)]
    #[must_use]
    pub const fn last_stats(&self) -> LayerDiffStats {
        self.last_stats
    }

    /// Reset the differ to "no previous frame" state. Use after a
    /// viewport / scale-factor change so the next frame conservatively
    /// damages everything.
    pub fn reset(&mut self) {
        self.previous = None;
        self.last_stats = LayerDiffStats::default();
    }
}

/// Recursive walker. Damage is pushed into `out`, stats into `stats`.
fn diff_layers(
    prev: &Arc<Layer>,
    curr: &Arc<Layer>,
    out: &mut Vec<Rect>,
    stats: &mut LayerDiffStats,
) {
    // The cornerstone: pointer-equal layers are the exact same subtree
    // in memory. Bump the stable-frames counter on the shared Arc so
    // Phase 4 can promote it, then short-circuit.
    if Arc::ptr_eq(prev, curr) {
        curr.bump_stable_count();
        stats.ptr_eq_hits = stats.ptr_eq_hits.saturating_add(1);
        return;
    }

    stats.recursions = stats.recursions.saturating_add(1);

    // Different layer ids or different content variants → full
    // subtree replacement. Damage = union of old + new bounds.
    if prev.id != curr.id || variant_id(&prev.content) != variant_id(&curr.content) {
        push_damage(out, stats, prev.paint_bounds);
        push_damage(out, stats, curr.paint_bounds);
        return;
    }

    match (&prev.content, &curr.content) {
        (
            LayerContent::Picture {
                primitives: pp,
                ids: pi,
            },
            LayerContent::Picture {
                primitives: cp,
                ids: ci,
            },
        ) => {
            // Same id + Picture variant. Cheap shared-Arc check before
            // falling back to the structural compare. If content arcs
            // match but the resolved property snapshot changed, classify
            // the change so callers can route a single-axis (e.g.
            // transform-only) fast path in the future.
            if Arc::ptr_eq(pp, cp) && Arc::ptr_eq(pi, ci) {
                if let Some(kind) = classify_property_diff(&prev.properties, &curr.properties) {
                    bump_property_change(stats, kind);
                    if prev.paint_bounds == curr.paint_bounds {
                        push_damage(out, stats, curr.paint_bounds);
                    } else {
                        push_damage(out, stats, prev.paint_bounds);
                        push_damage(out, stats, curr.paint_bounds);
                    }
                    return;
                }
                curr.bump_stable_count();
                stats.ptr_eq_hits = stats.ptr_eq_hits.saturating_add(1);
                return;
            }
            // Bounds changed → damage covers both old and new. Same
            // bounds with different content → damage at the shared
            // bounds.
            if prev.paint_bounds == curr.paint_bounds {
                push_damage(out, stats, curr.paint_bounds);
            } else {
                push_damage(out, stats, prev.paint_bounds);
                push_damage(out, stats, curr.paint_bounds);
            }
        }
        (LayerContent::Container { children: pc }, LayerContent::Container { children: cc }) => {
            diff_children(pc, cc, out, stats);
        }
        (
            LayerContent::Effect {
                kind: pk,
                child: pchild,
            },
            LayerContent::Effect {
                kind: ck,
                child: cchild,
            },
        ) => {
            if pk != ck {
                // Effect kind changed (e.g. blur radius bumped, or
                // mask params changed). Conservatively damage the
                // outset bounds on both sides.
                push_damage(out, stats, prev.paint_bounds);
                push_damage(out, stats, curr.paint_bounds);
            } else {
                diff_layers(pchild, cchild, out, stats);
            }
        }
        // variant_id check above already handled mismatched content
        // variants. This arm is unreachable but keeps the match
        // exhaustive without a wildcard.
        _ => unreachable!("variant_id pre-check covers cross-variant pairs"),
    }
}

/// Children-vector diff (audit I1: pair by id, not by index).
///
/// Positional prefix first: same-index pairs whose ids match are diffed
/// in place — the overwhelmingly common case (stable lists) allocates
/// nothing, exactly like the old index pairing. The first positional id
/// mismatch hands the remainder to [`diff_children_by_id`], so one head
/// insertion no longer misaligns every sibling pair behind it (the old
/// behavior damaged ~2N rects for a single insert into N children,
/// defeating partial repaint precisely where boundaries are densest).
fn diff_children(
    prev: &[Arc<Layer>],
    curr: &[Arc<Layer>],
    out: &mut Vec<Rect>,
    stats: &mut LayerDiffStats,
) {
    let common = prev.len().min(curr.len());
    let mut i = 0;
    while i < common && prev[i].id == curr[i].id {
        diff_layers(&prev[i], &curr[i], out, stats);
        i += 1;
    }
    if i == common {
        // Pure append/truncate (or equal lists): damage the unmatched
        // tail directly.
        // Disappeared children: damage their old bounds.
        for layer in &prev[common..] {
            push_damage(out, stats, layer.paint_bounds);
        }
        // Appeared children: damage their new bounds.
        for layer in &curr[common..] {
            push_damage(out, stats, layer.paint_bounds);
        }
        return;
    }
    diff_children_by_id(&prev[i..], &curr[i..], out, stats);
}

/// Id-matching fallback for the structurally-shifted remainder of a
/// child list.
///
/// Each current child is paired with the previous child of the same id
/// and recursed — `Arc::ptr_eq` then fires for moved-but-unchanged
/// children, and a moved child whose resolved properties drifted (same
/// id, shared content arcs, remapped `paint_bounds` — the D2
/// refreshed-cache-hit shape) still damages both rects through
/// `diff_layers`' property-only path. Unmatched previous children
/// (disappeared) and unmatched current children (appeared) damage their
/// own bounds.
///
/// Reorders are a visual change even for bit-identical layers:
/// Container children composite in order, so where siblings overlap, a
/// z-order swap changes pixels. Matched pairs whose previous indices
/// fall behind the running in-order chain are damaged at both bounds
/// (over-damage for non-overlapping reorders, never under-damage —
/// repainting the moved child's region re-composites every sibling
/// there in the new order).
fn diff_children_by_id(
    prev: &[Arc<Layer>],
    curr: &[Arc<Layer>],
    out: &mut Vec<Rect>,
    stats: &mut LayerDiffStats,
) {
    // Sibling ids are unique in practice (ElementIds / stable helper
    // ids); should duplicates ever appear, first-wins keeps exactly one
    // candidate per id and the losers degrade to disappeared/appeared
    // damage — conservative, never silent.
    let mut prev_by_id: FxHashMap<ElementId, (usize, &Arc<Layer>)> =
        FxHashMap::with_capacity_and_hasher(prev.len(), rustc_hash::FxBuildHasher);
    for (index, layer) in prev.iter().enumerate() {
        prev_by_id.entry(layer.id).or_insert((index, layer));
    }

    let mut matched = vec![false; prev.len()];
    // Greedy in-order chain over matched previous indices. A matched
    // pair whose previous index falls behind the chain head moved
    // backward relative to an already-visited sibling → reorder damage.
    // (Greedy is not minimal — one early out-of-order match can flag
    // later in-order pairs — but flagged pairs only over-damage.)
    let mut chain_head: Option<usize> = None;
    for curr_child in curr {
        let Some((prev_index, prev_child)) = prev_by_id.remove(&curr_child.id) else {
            // Appeared child: damage its new bounds.
            push_damage(out, stats, curr_child.paint_bounds);
            continue;
        };
        matched[prev_index] = true;
        let reordered = chain_head.is_some_and(|head| prev_index < head);
        if reordered {
            if prev_child.paint_bounds == curr_child.paint_bounds {
                push_damage(out, stats, curr_child.paint_bounds);
            } else {
                push_damage(out, stats, prev_child.paint_bounds);
                push_damage(out, stats, curr_child.paint_bounds);
            }
        } else {
            chain_head = Some(prev_index);
        }
        // Recurse regardless: content/property changes on a moved child
        // emit their own damage (duplicates coalesce downstream), and
        // ptr_eq hits keep bumping the stable counter.
        diff_layers(prev_child, curr_child, out, stats);
    }

    // Disappeared children: damage their old bounds.
    for (index, layer) in prev.iter().enumerate() {
        if !matched[index] {
            push_damage(out, stats, layer.paint_bounds);
        }
    }
}

/// Compact variant tag for cross-variant equality checks. Matching the
/// numeric value isn't load-bearing — only that distinct variants get
/// distinct values.
const fn variant_id(content: &LayerContent) -> u8 {
    match content {
        LayerContent::Picture { .. } => 0,
        LayerContent::Container { .. } => 1,
        LayerContent::Effect { .. } => 2,
    }
}

/// Push a non-empty damage rect into `out`, bumping the stat counter.
fn push_damage(out: &mut Vec<Rect>, stats: &mut LayerDiffStats, rect: Rect) {
    if rect.width() > 0.0 && rect.height() > 0.0 {
        out.push(rect);
        stats.damage_rects = stats.damage_rects.saturating_add(1);
    }
}

/// Bump the appropriate `LayerDiffStats` counter for a property-only change.
fn bump_property_change(stats: &mut LayerDiffStats, kind: PropertyOnlyChange) {
    let slot = match kind {
        PropertyOnlyChange::TransformOnly => &mut stats.transform_only_hits,
        PropertyOnlyChange::ClipOnly => &mut stats.clip_only_hits,
        PropertyOnlyChange::EffectOnly => &mut stats.effect_only_hits,
        PropertyOnlyChange::ScrollOnly => &mut stats.scroll_only_hits,
        PropertyOnlyChange::Mixed => &mut stats.property_mixed_hits,
    };
    *slot = slot.saturating_add(1);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::interaction::ElementId;
    use crate::layout::Rect;
    use crate::render::Primitive;
    use crate::render::layer::Layer;
    use crate::render::layer::raster_cache_state::PROMOTED_SENTINEL;
    use crate::render::primitives::GroupEffect;
    use crate::render::recorded::PrimitiveId;
    use crate::style::Color;

    use super::{LayerDiffStats, LayerTreeDiffer, diff_layers};

    fn rect_primitive(x: f32, y: f32, w: f32, h: f32) -> Primitive {
        Primitive::filled_rect(Rect::from_xywh(x, y, w, h), Color::RED)
    }

    fn picture(id: u64, bounds: Rect) -> Arc<Layer> {
        let primitives: Arc<[Primitive]> =
            Arc::from(vec![Primitive::filled_rect(bounds, Color::RED)]);
        let ids: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::root(id)]);
        Layer::picture(ElementId::from_raw(id), bounds, primitives, ids)
    }

    #[test]
    fn first_frame_damages_full_root_bounds() {
        let mut differ = LayerTreeDiffer::new();
        let root = picture(1, Rect::from_xywh(0.0, 0.0, 100.0, 100.0));

        let damage = differ.diff(&root);

        assert_eq!(damage, vec![Rect::from_xywh(0.0, 0.0, 100.0, 100.0)]);
        assert_eq!(differ.last_stats().damage_rects, 1);
        assert_eq!(differ.last_stats().recursions, 0);
        assert_eq!(differ.last_stats().ptr_eq_hits, 0);
    }

    #[test]
    fn identical_tree_via_arc_clone_emits_zero_damage_with_no_recursion() {
        // A clean RepaintBoundary returns Arc::clone of last frame's
        // layer. The differ must short-circuit at the root and emit
        // zero damage AND zero recursions.
        let root = picture(1, Rect::from_xywh(0.0, 0.0, 100.0, 100.0));
        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&root);

        let same = Arc::clone(&root);
        let damage = differ.diff(&same);

        assert!(damage.is_empty());
        assert_eq!(differ.last_stats().recursions, 0);
        assert_eq!(differ.last_stats().ptr_eq_hits, 1);
        assert_eq!(differ.last_stats().damage_rects, 0);
    }

    #[test]
    fn ptr_eq_hit_bumps_stable_count_on_shared_layer() {
        let root = picture(1, Rect::from_xywh(0.0, 0.0, 100.0, 100.0));
        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&root);
        let initial = root.raster_cache_state();

        let _ = differ.diff(&Arc::clone(&root));
        assert_eq!(root.raster_cache_state(), initial + 1);

        let _ = differ.diff(&Arc::clone(&root));
        assert_eq!(root.raster_cache_state(), initial + 2);
    }

    #[test]
    fn single_child_replacement_damages_old_and_new_bounds() {
        let prev_child = picture(7, Rect::from_xywh(0.0, 0.0, 10.0, 10.0));
        let prev_root = Layer::container(ElementId::from_raw(1), vec![prev_child]);
        let curr_child = picture(7, Rect::from_xywh(50.0, 50.0, 20.0, 20.0));
        let curr_root = Layer::container(ElementId::from_raw(1), vec![curr_child]);

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&prev_root);
        let damage = differ.diff(&curr_root);

        // Same id + same Picture variant + bounds changed → both
        // old + new bounds.
        assert_eq!(damage.len(), 2);
        assert!(damage.contains(&Rect::from_xywh(0.0, 0.0, 10.0, 10.0)));
        assert!(damage.contains(&Rect::from_xywh(50.0, 50.0, 20.0, 20.0)));
    }

    #[test]
    fn arc_ptr_eq_child_inside_container_skips_recursion() {
        // Build prev root with two children. Curr root reuses one
        // child via Arc::clone and replaces the other. The reused
        // child should be ptr_eq-skipped; the replaced child should
        // damage its bounds.
        let stable_child = picture(1, Rect::from_xywh(0.0, 0.0, 10.0, 10.0));
        let changing_a = picture(2, Rect::from_xywh(50.0, 0.0, 10.0, 10.0));
        let changing_b = picture(2, Rect::from_xywh(60.0, 0.0, 10.0, 10.0));

        let prev_root = Layer::container(
            ElementId::from_raw(99),
            vec![Arc::clone(&stable_child), changing_a],
        );
        let curr_root = Layer::container(ElementId::from_raw(99), vec![stable_child, changing_b]);

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&prev_root);
        let damage = differ.diff(&curr_root);

        // Damage = changing child's old + new bounds. Stable child:
        // zero damage, recorded as a ptr_eq hit.
        assert_eq!(damage.len(), 2);
        let stats = differ.last_stats();
        assert_eq!(
            stats.ptr_eq_hits, 1,
            "stable child should be ptr_eq-skipped"
        );
        // Recursions: container itself + the changing child = 2.
        assert_eq!(stats.recursions, 2);
    }

    #[test]
    fn appeared_child_damages_only_new_bounds() {
        let prev_root = Layer::container(ElementId::from_raw(1), vec![]);
        let new_child = picture(2, Rect::from_xywh(0.0, 0.0, 10.0, 10.0));
        let curr_root = Layer::container(ElementId::from_raw(1), vec![new_child]);

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&prev_root);
        let damage = differ.diff(&curr_root);

        assert_eq!(damage, vec![Rect::from_xywh(0.0, 0.0, 10.0, 10.0)]);
    }

    #[test]
    fn disappeared_child_damages_old_bounds() {
        let dropped = picture(2, Rect::from_xywh(0.0, 0.0, 10.0, 10.0));
        let prev_root = Layer::container(ElementId::from_raw(1), vec![dropped]);
        let curr_root = Layer::container(ElementId::from_raw(1), vec![]);

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&prev_root);
        let damage = differ.diff(&curr_root);

        assert_eq!(damage, vec![Rect::from_xywh(0.0, 0.0, 10.0, 10.0)]);
    }

    #[test]
    fn id_change_damages_old_and_new_subtree() {
        // Same Picture variant, same bounds, but different id → the
        // tree was structurally replaced. Damage both sides.
        let prev_root = picture(1, Rect::from_xywh(0.0, 0.0, 10.0, 10.0));
        let curr_root = picture(2, Rect::from_xywh(0.0, 0.0, 10.0, 10.0));

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&prev_root);
        let damage = differ.diff(&curr_root);

        // Both sides have the same bounds, so push_damage emits the
        // same rect twice. The renderer's coalescer deduplicates.
        assert_eq!(damage.len(), 2);
    }

    #[test]
    fn effect_kind_change_damages_outset_bounds() {
        let inner = picture(1, Rect::from_xywh(10.0, 10.0, 20.0, 20.0));
        let prev = Layer::effect(
            ElementId::from_raw(99),
            GroupEffect::Blur(2.0),
            Arc::clone(&inner),
        );
        let curr = Layer::effect(
            ElementId::from_raw(99),
            GroupEffect::Blur(8.0),
            Arc::clone(&inner),
        );

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&prev);
        let damage = differ.diff(&curr);

        // Different blur radii → both outset bounds damaged.
        assert_eq!(damage.len(), 2);
        assert!(damage.contains(&prev.paint_bounds));
        assert!(damage.contains(&curr.paint_bounds));
    }

    #[test]
    fn effect_kind_unchanged_recurses_into_child() {
        let prev_inner = picture(1, Rect::from_xywh(10.0, 10.0, 20.0, 20.0));
        let curr_inner = picture(1, Rect::from_xywh(50.0, 10.0, 20.0, 20.0));
        let prev = Layer::effect(ElementId::from_raw(99), GroupEffect::Blur(2.0), prev_inner);
        let curr = Layer::effect(ElementId::from_raw(99), GroupEffect::Blur(2.0), curr_inner);

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&prev);
        let damage = differ.diff(&curr);

        // Child bounds changed → both child bounds damaged. The
        // effect outset is already baked into each child layer's
        // paint_bounds by Layer::effect, so we don't double-outset
        // here.
        assert_eq!(damage.len(), 2);
        assert!(damage.contains(&Rect::from_xywh(10.0, 10.0, 20.0, 20.0)));
        assert!(damage.contains(&Rect::from_xywh(50.0, 10.0, 20.0, 20.0)));
    }

    #[test]
    fn variant_change_damages_full_subtree() {
        // Container → Picture at the same id triggers full subtree
        // replacement damage.
        let prev = Layer::container(
            ElementId::from_raw(1),
            vec![picture(2, Rect::from_xywh(0.0, 0.0, 10.0, 10.0))],
        );
        let curr = picture(1, Rect::from_xywh(0.0, 0.0, 10.0, 10.0));

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&prev);
        let damage = differ.diff(&curr);

        assert_eq!(damage.len(), 2);
    }

    #[test]
    fn deep_tree_with_one_changed_leaf_only_damages_that_leaf() {
        // A 3-deep container tree with two children at the leaf. One
        // leaf changes; the other is reused via Arc::clone. Verify
        // damage is scoped to the changed leaf, recursions are
        // bounded by the path depth, and ptr_eq_hits cover the
        // shared subtrees.
        let stable_leaf = picture(10, Rect::from_xywh(0.0, 0.0, 5.0, 5.0));
        let prev_changing = picture(11, Rect::from_xywh(100.0, 100.0, 5.0, 5.0));
        let curr_changing = picture(11, Rect::from_xywh(200.0, 200.0, 5.0, 5.0));

        let prev_mid = Layer::container(
            ElementId::from_raw(20),
            vec![Arc::clone(&stable_leaf), prev_changing],
        );
        let curr_mid = Layer::container(ElementId::from_raw(20), vec![stable_leaf, curr_changing]);

        let prev_root = Layer::container(ElementId::from_raw(30), vec![prev_mid]);
        let curr_root = Layer::container(ElementId::from_raw(30), vec![curr_mid]);

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&prev_root);
        let damage = differ.diff(&curr_root);

        assert_eq!(damage.len(), 2, "damage = changed leaf old + new bounds");
        assert!(damage.contains(&Rect::from_xywh(100.0, 100.0, 5.0, 5.0)));
        assert!(damage.contains(&Rect::from_xywh(200.0, 200.0, 5.0, 5.0)));
        let stats = differ.last_stats();
        // The stable leaf at depth 2 is the ptr_eq hit; both
        // containers and the changing leaf recurse → 3 recursions.
        assert_eq!(stats.ptr_eq_hits, 1);
        assert_eq!(stats.recursions, 3);
    }

    #[test]
    fn reset_clears_previous_so_next_diff_treats_input_as_first_frame() {
        let root = picture(1, Rect::from_xywh(0.0, 0.0, 10.0, 10.0));
        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&root);

        differ.reset();
        let damage = differ.diff(&root);
        // After reset, the next frame is treated as a fresh first
        // paint (full bounds damaged).
        assert_eq!(damage, vec![Rect::from_xywh(0.0, 0.0, 10.0, 10.0)]);
    }

    #[test]
    fn zero_size_damage_rect_is_dropped() {
        // Push a 0-size rect through and confirm no damage emitted.
        let mut out = Vec::new();
        let mut stats = LayerDiffStats::default();
        super::push_damage(&mut out, &mut stats, Rect::from_xywh(0.0, 0.0, 0.0, 10.0));
        super::push_damage(&mut out, &mut stats, Rect::from_xywh(0.0, 0.0, 10.0, 0.0));
        assert!(out.is_empty());
        assert_eq!(stats.damage_rects, 0);

        super::push_damage(&mut out, &mut stats, Rect::from_xywh(0.0, 0.0, 1.0, 1.0));
        assert_eq!(out.len(), 1);
        assert_eq!(stats.damage_rects, 1);
    }

    #[test]
    fn promoted_layer_stays_at_sentinel_through_diff() {
        let root = picture(1, Rect::from_xywh(0.0, 0.0, 10.0, 10.0));
        root.raster_cache_state
            .store(PROMOTED_SENTINEL, std::sync::atomic::Ordering::Relaxed);
        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&root);

        let _ = differ.diff(&Arc::clone(&root));
        // Promoted layers don't bump past the sentinel.
        assert_eq!(root.raster_cache_state(), PROMOTED_SENTINEL);
    }

    /// Build two `Arc<Layer>` Pictures that share the same primitive
    /// and id arcs but carry different resolved `LayerProperties`. The
    /// arcs being shared is the precondition for the property-only diff
    /// path to fire.
    fn shared_picture_with_properties(
        bounds: Rect,
        properties: super::LayerProperties,
    ) -> (Arc<Layer>, Arc<[Primitive]>, Arc<[PrimitiveId]>) {
        let primitives: Arc<[Primitive]> = Arc::from(vec![rect_primitive(
            bounds.left(),
            bounds.top(),
            bounds.width(),
            bounds.height(),
        )]);
        let ids: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::root(1)]);
        let layer = Layer::picture_with_properties(
            ElementId::from_raw(1),
            bounds,
            Arc::clone(&primitives),
            Arc::clone(&ids),
            crate::render::PropertyNodeRefs::ROOT,
            properties,
        );
        (layer, primitives, ids)
    }

    #[test]
    fn classify_property_diff_returns_none_for_equal_snapshots() {
        let a = super::LayerProperties::ROOT;
        let b = super::LayerProperties::ROOT;
        assert_eq!(super::classify_property_diff(&a, &b), None);
    }

    #[test]
    fn classify_property_diff_returns_transform_only_when_only_transform_changes() {
        let a = super::LayerProperties::ROOT;
        let b = super::LayerProperties {
            world_transform: crate::layout::Transform2D::translate(10.0, 0.0),
            ..a
        };
        assert_eq!(
            super::classify_property_diff(&a, &b),
            Some(super::PropertyOnlyChange::TransformOnly)
        );
    }

    #[test]
    fn classify_property_diff_returns_mixed_when_two_axes_change() {
        let a = super::LayerProperties::ROOT;
        let b = super::LayerProperties {
            world_transform: crate::layout::Transform2D::translate(10.0, 0.0),
            opacity: 0.5,
            ..a
        };
        assert_eq!(
            super::classify_property_diff(&a, &b),
            Some(super::PropertyOnlyChange::Mixed)
        );
    }

    #[test]
    fn shared_arcs_with_transform_only_change_emit_damage_and_bump_classifier() {
        // Same primitive + id arcs, but different world_transform on the
        // resolved snapshot. The differ should:
        //   - Detect ptr-eq on the content arcs,
        //   - Spot the property change,
        //   - Bump `transform_only_hits`,
        //   - Emit damage covering the shared paint_bounds.
        let bounds = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        let (prev, primitives, ids) =
            shared_picture_with_properties(bounds, super::LayerProperties::ROOT);
        let curr_properties = super::LayerProperties {
            world_transform: crate::layout::Transform2D::translate(5.0, 0.0),
            ..super::LayerProperties::ROOT
        };
        let curr = Layer::picture_with_properties(
            ElementId::from_raw(1),
            bounds,
            primitives,
            ids,
            crate::render::PropertyNodeRefs::ROOT,
            curr_properties,
        );

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&prev);
        let damage = differ.diff(&curr);

        assert_eq!(damage, vec![bounds]);
        let stats = differ.last_stats();
        assert_eq!(stats.transform_only_hits, 1);
        assert_eq!(stats.clip_only_hits, 0);
        assert_eq!(stats.effect_only_hits, 0);
        assert_eq!(stats.scroll_only_hits, 0);
        assert_eq!(stats.property_mixed_hits, 0);
        // The property-only branch returns BEFORE bumping stable count.
        // A future ADR-003 composite-only damage path may revisit that.
        assert_eq!(stats.ptr_eq_hits, 0);
    }

    #[test]
    fn shared_arcs_with_mixed_property_change_bump_mixed_counter() {
        let bounds = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        let (prev, primitives, ids) =
            shared_picture_with_properties(bounds, super::LayerProperties::ROOT);
        let curr_properties = super::LayerProperties {
            world_transform: crate::layout::Transform2D::translate(5.0, 0.0),
            opacity: 0.5,
            ..super::LayerProperties::ROOT
        };
        let curr = Layer::picture_with_properties(
            ElementId::from_raw(1),
            bounds,
            primitives,
            ids,
            crate::render::PropertyNodeRefs::ROOT,
            curr_properties,
        );

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&prev);
        let damage = differ.diff(&curr);

        assert_eq!(damage, vec![bounds]);
        assert_eq!(differ.last_stats().property_mixed_hits, 1);
        assert_eq!(differ.last_stats().transform_only_hits, 0);
    }

    #[test]
    fn shared_arcs_with_equal_properties_short_circuit_via_ptr_eq() {
        // Sanity: when the resolved snapshot is bitwise-equal across
        // frames, the property-only branch is silent and the inner
        // Arc::ptr_eq fast path still fires.
        let bounds = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        let (prev, primitives, ids) =
            shared_picture_with_properties(bounds, super::LayerProperties::ROOT);
        let curr = Layer::picture_with_properties(
            ElementId::from_raw(1),
            bounds,
            primitives,
            ids,
            crate::render::PropertyNodeRefs::ROOT,
            super::LayerProperties::ROOT,
        );

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&prev);
        let damage = differ.diff(&curr);

        assert!(damage.is_empty());
        let stats = differ.last_stats();
        assert_eq!(stats.ptr_eq_hits, 1);
        assert_eq!(stats.transform_only_hits, 0);
        assert_eq!(stats.property_mixed_hits, 0);
    }

    #[test]
    fn head_insertion_damages_only_the_inserted_child() {
        // Audit I1: one insertion at the head of a child list must not
        // misalign every sibling pair. A/B/C are ptr-identical Arcs
        // across frames; only N is new. Damage must cover exactly N's
        // bounds, and the reused children must register as ptr_eq hits
        // (their stable counters keep climbing toward promotion).
        let a = picture(10, Rect::from_xywh(0.0, 0.0, 10.0, 10.0));
        let b = picture(11, Rect::from_xywh(20.0, 0.0, 10.0, 10.0));
        let c = picture(12, Rect::from_xywh(40.0, 0.0, 10.0, 10.0));
        let n = picture(13, Rect::from_xywh(60.0, 0.0, 10.0, 10.0));

        let prev_root = Layer::container(
            ElementId::from_raw(1),
            vec![Arc::clone(&a), Arc::clone(&b), Arc::clone(&c)],
        );
        let curr_root = Layer::container(ElementId::from_raw(1), vec![n, a, b, c]);

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&prev_root);
        let damage = differ.diff(&curr_root);

        assert_eq!(
            damage,
            vec![Rect::from_xywh(60.0, 0.0, 10.0, 10.0)],
            "one head insertion must damage exactly the inserted child"
        );
        let stats = differ.last_stats();
        assert_eq!(
            stats.ptr_eq_hits, 3,
            "the three reused children must short-circuit via ptr_eq"
        );
    }

    #[test]
    fn head_removal_damages_only_the_removed_child() {
        let a = picture(10, Rect::from_xywh(0.0, 0.0, 10.0, 10.0));
        let b = picture(11, Rect::from_xywh(20.0, 0.0, 10.0, 10.0));
        let c = picture(12, Rect::from_xywh(40.0, 0.0, 10.0, 10.0));

        let prev_root = Layer::container(
            ElementId::from_raw(1),
            vec![Arc::clone(&a), Arc::clone(&b), Arc::clone(&c)],
        );
        let curr_root = Layer::container(ElementId::from_raw(1), vec![b, c]);

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&prev_root);
        let damage = differ.diff(&curr_root);

        assert_eq!(
            damage,
            vec![Rect::from_xywh(0.0, 0.0, 10.0, 10.0)],
            "one head removal must damage exactly the removed child"
        );
        assert_eq!(differ.last_stats().ptr_eq_hits, 2);
    }

    #[test]
    fn moved_child_with_drifted_properties_damages_old_and_new_bounds() {
        // The D2 interaction the id-matcher must preserve: a child that
        // shifted POSITION IN THE LIST and also moved ON SCREEN (same
        // id, shared content arcs, refreshed property snapshot + remapped
        // paint_bounds — the repaint_boundary drifted-cache-hit shape)
        // must still damage both its old and new rects through the
        // property-only diff path. Id-matching must never turn "moved
        // and drifted" into "clean".
        let stable = picture(10, Rect::from_xywh(100.0, 0.0, 10.0, 10.0));

        let old_bounds = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        let (prev_moving, primitives, ids) =
            shared_picture_with_properties(old_bounds, super::LayerProperties::ROOT);
        let new_bounds = Rect::from_xywh(30.0, 0.0, 10.0, 10.0);
        let curr_moving = Layer::picture_with_properties(
            ElementId::from_raw(1),
            new_bounds,
            primitives,
            ids,
            crate::render::PropertyNodeRefs::ROOT,
            super::LayerProperties {
                world_transform: crate::layout::Transform2D::translate(30.0, 0.0),
                ..super::LayerProperties::ROOT
            },
        );

        // The moving child also changes its slot: [moving, stable] →
        // [stable, moving].
        let prev_root = Layer::container(
            ElementId::from_raw(99),
            vec![prev_moving, Arc::clone(&stable)],
        );
        let curr_root = Layer::container(ElementId::from_raw(99), vec![stable, curr_moving]);

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&prev_root);
        let damage = differ.diff(&curr_root);

        assert!(
            damage.contains(&old_bounds),
            "drifted child's old bounds must damage; got {damage:?}"
        );
        assert!(
            damage.contains(&new_bounds),
            "drifted child's new bounds must damage; got {damage:?}"
        );
        assert_eq!(
            differ.last_stats().transform_only_hits,
            1,
            "the drift must route through the property-only diff path"
        );
    }

    #[test]
    fn zorder_swap_of_identical_children_still_damages() {
        // Two ptr-identical children swap list order. The layers
        // themselves are unchanged, but Container children composite in
        // order — where they overlap, the swap IS a visual change. The
        // id-matcher must not classify a reorder as clean.
        let a = picture(10, Rect::from_xywh(0.0, 0.0, 10.0, 10.0));
        let b = picture(11, Rect::from_xywh(5.0, 5.0, 10.0, 10.0));

        let prev_root =
            Layer::container(ElementId::from_raw(1), vec![Arc::clone(&a), Arc::clone(&b)]);
        let curr_root = Layer::container(ElementId::from_raw(1), vec![b, a]);

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&prev_root);
        let damage = differ.diff(&curr_root);

        assert!(
            !damage.is_empty(),
            "a z-order swap of overlapping children is a visual change"
        );
        assert!(
            damage.contains(&Rect::from_xywh(0.0, 0.0, 10.0, 10.0)),
            "damage must cover the out-of-order child; got {damage:?}"
        );
    }

    #[test]
    fn picture_arc_ptr_eq_short_circuits_inside_same_id_pair() {
        // Same id, Picture content, with the same Arc<[Primitive]>
        // and Arc<[PrimitiveId]>. The inner Arc::ptr_eq fast path
        // should fire, bumping stable count and emitting no damage.
        let primitives: Arc<[Primitive]> = Arc::from(vec![rect_primitive(0.0, 0.0, 10.0, 10.0)]);
        let ids: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::root(0)]);
        let bounds = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        let prev = Layer::picture(
            ElementId::from_raw(1),
            bounds,
            Arc::clone(&primitives),
            Arc::clone(&ids),
        );
        let curr = Layer::picture(ElementId::from_raw(1), bounds, primitives, ids);

        let mut out = Vec::new();
        let mut stats = LayerDiffStats::default();
        diff_layers(&prev, &curr, &mut out, &mut stats);

        assert!(out.is_empty());
        assert_eq!(stats.ptr_eq_hits, 1, "inner Arc::ptr_eq must fire");
        assert_eq!(
            stats.recursions, 1,
            "outer pair still counts as a recursion"
        );
    }
}
