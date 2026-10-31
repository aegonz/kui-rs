//! The single layout authority — `LayoutOwner` (spec §7/§8).
//!
//! Owns the per-node layout cache, the `nodes_needing_layout` dirty-list, the
//! `mark_needs_layout` walk-to-boundary, and the `flush_layout` drain. Built
//! additively in Phase 2 and wired into `ViewContainer` in Phase 3, so most of
//! it is intentionally unused until then.
#![allow(dead_code)]

use rustc_hash::{FxHashMap, FxHashSet};

use crate::frame::{DeferredWork, Lane};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Size};

/// Per-node layout bookkeeping owned by the [`LayoutOwner`]. Replaces the
/// `LifecycleElement` memo plus the six container self-caches with one record.
///
/// The (constraints → size) cache holds TWO entries (audit H4): two-pass
/// containers legitimately alternate a child between two proposals per
/// layout — Flex lays an auto-basis growing child under `Unconstrained`
/// (measure) then `Exact(grown)` (final), Frame re-stretches a smaller
/// child at a tight `Exact(own)` after its loose measure. A single slot
/// made the two proposals evict each other, so EVERY relayout of such a
/// container re-laid the whole child subtree twice (compounding 2^depth
/// for nesting). With one spare entry both steady-state proposals hit.
#[derive(Debug, Clone)]
struct LayoutNode {
    /// Parent in the element tree (`None` for the root). Needed so
    /// `mark_needs_layout` can walk upward; today's tree is parent-less, which
    /// is why invalidation used to be a top-down flag walk.
    parent: Option<ElementId>,
    /// Direct children, shallowest-first, used to clear a subtree on relayout.
    children: Vec<ElementId>,
    /// Depth from the root; the dirty-list is drained shallowest-first.
    depth: u32,
    /// The constraints this node was last laid out with. A cache hit requires
    /// `last_constraints == incoming` (and `!needs_layout`).
    last_constraints: Option<BoxConstraints>,
    /// The size produced by the last layout, returned on a cache hit.
    cached_size: Option<Size>,
    /// One-entry overflow of the cache: the previous (constraints, size)
    /// pair, demoted from the `last_*` slot when a layout under DIFFERENT
    /// constraints is recorded. Checked second on lookup. Wiped whenever a
    /// record follows a `needs_layout` invalidation — entries recorded
    /// before the invalidation are stale for the changed content.
    prev_constraints: Option<BoxConstraints>,
    /// The size paired with [`Self::prev_constraints`].
    prev_cached_size: Option<Size>,
    /// Set by `mark_needs_layout`; cleared when the node is (re)laid out.
    needs_layout: bool,
    /// Recomputed each layout from [`is_relayout_boundary`]; stored so the mark
    /// walk can decide where to stop without re-deriving.
    is_relayout_boundary: bool,
    /// Coordinator ancestor that must participate when a descendant boundary
    /// relayouts (for example Table header/frozen-band synchronization).
    observes_descendant_layout: bool,
    /// This disconnected topology root has a later scoped layout driver that
    /// consumes promoted dirtiness (currently `OverlayLayerElement`).
    is_deferred_layout_root: bool,
}

impl LayoutNode {
    fn new(parent: Option<ElementId>, depth: u32) -> Self {
        Self {
            parent,
            children: Vec::new(),
            depth,
            last_constraints: None,
            cached_size: None,
            prev_constraints: None,
            prev_cached_size: None,
            // Nodes start clean; reconcile marks newly-mounted elements (§10).
            needs_layout: false,
            is_relayout_boundary: false,
            observes_descendant_layout: false,
            is_deferred_layout_root: false,
        }
    }
}

/// The single layout authority (spec §7).
///
/// Holds the per-node cache, the `nodes_needing_layout` dirty-list, and the
/// `mark`/`flush` driver. One mark entry point; elements never set layout
/// flags or own caches.
#[derive(Debug, Default)]
pub struct LayoutOwner {
    /// Per-node records. Every layout lookup hashes an id, so the table uses
    /// FxHash: ids are minted internally (no HashDoS exposure), and a fixed
    /// hasher makes the pass at which churn regrows the table depend on the
    /// ids alone rather than on a per-instance random seed.
    nodes: FxHashMap<ElementId, LayoutNode>,
    /// Relayout roots awaiting `flush_layout`, in enqueue order. Each is a
    /// boundary (or rootless); a malformed topology uses its dirty source as a
    /// sentinel so the container can take its sound full-layout fallback. The
    /// drain sorts by depth (stable, so enqueue order breaks ties); membership
    /// is tracked by [`Self::pending_boundaries`] so the per-mark dedup is O(1)
    /// instead of a linear scan (audit H5 — many boundaries dirtied by one
    /// event made the enqueue O(k²)).
    nodes_needing_layout: Vec<ElementId>,
    /// Mirror of [`Self::nodes_needing_layout`] for O(1) `contains`.
    /// Invariant: the set and the Vec hold exactly the same ids; both are
    /// drained/cleared together.
    pending_boundaries: FxHashSet<ElementId>,
    /// Retained work stack for [`Self::clear_subtree_needs_layout`], so the
    /// per-boundary subtree clear on every incremental relayout does not
    /// allocate.
    subtree_stack: Vec<ElementId>,
    /// Work deferred during layout (FW1'), in the order deferred, until the
    /// container hands it to the frame step. [`Self::clear`] keeps it: it is
    /// a frame's output, not layout cache.
    deferred: Vec<DeferredWork>,
}

impl LayoutOwner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Defer `target`'s `lane` work to a later frame (FW1'). A repeat in
    /// the same frame is dropped.
    pub(crate) fn defer(&mut self, target: ElementId, lane: Lane) {
        let work = DeferredWork::Lane { target, lane };
        if !self.deferred.contains(&work) {
            self.deferred.push(work);
        }
    }

    /// Move what layout deferred into `out`.
    pub(crate) fn take_deferred_into(&mut self, out: &mut Vec<DeferredWork>) {
        out.append(&mut self.deferred);
    }

    /// Drop all cached layout state. The v1 container driver calls this each
    /// frame to force a full relayout through the new single-pass pipeline; the
    /// dirty-list / relayout-boundary optimization that makes this incremental
    /// (only re-laying-out marked subtrees) lands in Phase 6.
    pub(crate) fn clear(&mut self) {
        self.nodes.clear();
        self.nodes_needing_layout.clear();
        self.pending_boundaries.clear();
    }

    /// Forget one element that left the tree: drop its record, dequeue it if
    /// it awaits relayout (keeping the queue and its membership set in sync),
    /// and unlink it from its parent's child list. Unknown ids are a no-op.
    ///
    /// This is the per-element removal path for incremental frames, driven
    /// by the unmount walk's retirement log: layout-time recycling
    /// (`VirtualGrid`, the table header recycler) retires elements without a
    /// structural change, so neither [`Self::clear`] (full relayouts) nor
    /// [`Self::retain_live`] (overlay structure changes) would ever see them.
    ///
    /// A retired id is usually gone for good, but it can come back:
    /// `VirtualGrid` and `ScrollView` mint each scrollbar's id once and
    /// re-add the bar under it when overflow returns. Forgetting is still
    /// correct, and needed: the record describes the removed instance, so
    /// dropping it makes the re-added element's next layout a cache miss that
    /// runs the new instance's `layout` (a hit would skip it) and records it
    /// afresh. The host drains the log at the end of every rebuild and before
    /// and after each layout pass, so the forget lands before the re-add
    /// writes its fresh record. The one overlap is a bar removed and re-added
    /// within a single layout pass: for that pass the re-add may hit the
    /// removed bar's record (harmless, a bar's size is its tight track) or
    /// lose its fresh record to the post-layout drain; either way its next
    /// layout is a miss that re-measures it.
    ///
    /// O(1) apart from the rare cases that need a linear fix-up: a retired
    /// id still queued for relayout, or a parent with a populated child list
    /// (only [`Self::set_node`] builds those; the production layout walk
    /// links parents only).
    pub(crate) fn forget(&mut self, id: ElementId) {
        if self.pending_boundaries.remove(&id) {
            self.nodes_needing_layout.retain(|queued| *queued != id);
        }
        let Some(node) = self.nodes.remove(&id) else {
            return;
        };
        if let Some(parent) = node.parent
            && let Some(parent_node) = self.nodes.get_mut(&parent)
            && !parent_node.children.is_empty()
        {
            parent_node.children.retain(|child| *child != id);
        }
    }

    /// Atomically prune all retained owner state to the current live element
    /// census. This keeps topology, cache, and dirty-queue membership aligned
    /// when element subtrees leave the retained tree.
    pub(crate) fn retain_live(&mut self, mut is_live: impl FnMut(ElementId) -> bool) {
        self.nodes.retain(|id, _| is_live(*id));
        self.nodes_needing_layout.retain(|id| is_live(*id));
        self.pending_boundaries.retain(|id| is_live(*id));
        for node in self.nodes.values_mut() {
            node.children.retain(|id| is_live(*id));
        }
    }

    #[cfg(any(test, feature = "test-introspection"))]
    pub(crate) fn node_ids_snapshot(&self) -> FxHashSet<ElementId> {
        self.nodes.keys().copied().collect()
    }

    #[cfg(any(test, feature = "test-introspection"))]
    pub(crate) fn pending_layout_ids_snapshot(&self) -> Vec<ElementId> {
        self.nodes_needing_layout.clone()
    }

    #[cfg(any(test, feature = "test-introspection"))]
    pub(crate) fn pending_layout_set_snapshot(&self) -> FxHashSet<ElementId> {
        self.pending_boundaries.clone()
    }

    /// Insert or update a node's topology and boundary flag, linking it into
    /// its parent's child list. In production this is maintained by reconcile
    /// (parent/depth) and refreshed at layout time (boundary flag); it is also
    /// the Phase 2 test setup entry point.
    pub(crate) fn set_node(
        &mut self,
        id: ElementId,
        parent: Option<ElementId>,
        depth: u32,
        is_relayout_boundary: bool,
    ) {
        {
            let node = self
                .nodes
                .entry(id)
                .or_insert_with(|| LayoutNode::new(parent, depth));
            node.parent = parent;
            node.depth = depth;
            node.is_relayout_boundary = is_relayout_boundary;
        }
        if let Some(parent_id) = parent
            && let Some(parent_node) = self.nodes.get_mut(&parent_id)
            && !parent_node.children.contains(&id)
        {
            parent_node.children.push(id);
        }
    }

    /// Mark `id` layout-dirty and enqueue the shallowest relayout root required
    /// for a sound incremental replay (spec §6).
    ///
    /// Ordinarily this dirties `id` through its nearest relayout boundary. If
    /// an ancestor observes descendant layout, the walk instead stays
    /// contiguous through the highest such coordinator and stops at the first
    /// boundary at-or-above it. This prevents a clean cached wrapper between a
    /// provider/coordinator and the dirty leaf from cutting off the replay.
    /// Clean siblings are never touched. Both parent walks are allocation-free
    /// and bounded by the retained node count.
    pub(crate) fn mark_needs_layout(&mut self, id: ElementId) {
        if !self.nodes.contains_key(&id) {
            return;
        }

        // Pass 1 validates the complete retained parent chain and selects the
        // rootmost observing coordinator. A missing link or cycle cannot be
        // incrementally classified, so enqueue the live source as a sentinel;
        // `ViewContainer`'s layout-root lookup will reject it and run the full
        // fallback. Unknown source ids remain the no-op handled above.
        let Some(required) = self.highest_observing_ancestor_or_source(id) else {
            self.enqueue_malformed_source(id);
            return;
        };

        // Pass 2 dirties one contiguous source→required→outer-boundary path.
        // Do not short-circuit already-dirty nodes: the pending list may have
        // been drained while their flags deliberately remain set.
        if !self.mark_contiguous_path_to_required_boundary(id, required) {
            // The first pass established this topology, so failure here is only
            // defensive against malformed retained state. Preserve soundness
            // through the same full-pass sentinel.
            self.enqueue_malformed_source(id);
        }
    }

    /// Return `source` when there is no observing ancestor, otherwise the
    /// highest/rootmost observer on its validated parent chain. `None` means a
    /// missing parent link or a cycle.
    fn highest_observing_ancestor_or_source(&self, source: ElementId) -> Option<ElementId> {
        let mut required = source;
        let mut current = Some(source);
        for _ in 0..=self.nodes.len() {
            let Some(id) = current else {
                return Some(required);
            };
            let node = self.nodes.get(&id)?;
            if node.observes_descendant_layout {
                required = id;
            }
            current = node.parent;
        }
        None
    }

    /// Dirty every node from `source` through `required`, crossing inner
    /// relayout boundaries, then stop and enqueue at the first boundary (or
    /// rootless node) at-or-above `required`.
    fn mark_contiguous_path_to_required_boundary(
        &mut self,
        source: ElementId,
        required: ElementId,
    ) -> bool {
        let node_count = self.nodes.len();
        let mut current = source;
        let mut reached_required = false;
        for _ in 0..=node_count {
            let Some((parent, is_boundary)) = self
                .nodes
                .get(&current)
                .map(|node| (node.parent, node.is_relayout_boundary))
            else {
                return false;
            };
            self.nodes
                .get_mut(&current)
                .expect("node observed immediately above")
                .needs_layout = true;
            reached_required |= current == required;

            if reached_required && (is_boundary || parent.is_none()) {
                self.enqueue_layout_root(current);
                return true;
            }

            let Some(parent) = parent else {
                return false;
            };
            current = parent;
        }
        false
    }

    fn enqueue_layout_root(&mut self, id: ElementId) {
        if self.pending_boundaries.insert(id) {
            self.nodes_needing_layout.push(id);
        }
    }

    fn enqueue_malformed_source(&mut self, id: ElementId) {
        let Some(node) = self.nodes.get_mut(&id) else {
            return;
        };
        node.needs_layout = true;
        self.enqueue_layout_root(id);
    }

    pub(crate) fn set_observes_descendant_layout(&mut self, id: ElementId, observes: bool) {
        self.nodes
            .entry(id)
            .or_insert_with(|| LayoutNode::new(None, 0))
            .observes_descendant_layout = observes;
    }

    /// Drain the dirty-list shallowest-first, re-laying-out each boundary whose
    /// `needs_layout` is still set (spec §8). An empty list returns immediately
    /// (a quiet frame does zero traversal). `relayout(id)` performs the actual
    /// subtree layout; in Phase 2 it is a recording stub, in Phase 3 it invokes
    /// `Element::layout` through a `LayoutCtx`.
    fn flush_layout(&mut self, mut relayout: impl FnMut(ElementId)) {
        if self.nodes_needing_layout.is_empty() {
            return;
        }
        let mut dirty = std::mem::take(&mut self.nodes_needing_layout);
        self.pending_boundaries.clear();
        // Shallowest-first: a shallow boundary's relayout clears its whole
        // subtree, so a deeper boundary already in the list is then skipped.
        dirty.sort_by_key(|id| self.nodes.get(id).map_or(0, |n| n.depth));
        for id in dirty {
            let still_dirty = self.nodes.get(&id).is_some_and(|n| n.needs_layout);
            if still_dirty {
                relayout(id);
                self.clear_subtree_needs_layout(id);
            }
        }
    }

    /// Clear `needs_layout` across `id` and all descendants — models a boundary
    /// relayout having re-measured its entire dirty subtree. Runs once per
    /// re-laid boundary on every incremental frame, so the walk reuses a
    /// retained stack instead of allocating one.
    pub(crate) fn clear_subtree_needs_layout(&mut self, id: ElementId) {
        let mut stack = std::mem::take(&mut self.subtree_stack);
        debug_assert!(stack.is_empty());
        stack.push(id);
        while let Some(current) = stack.pop() {
            if let Some(node) = self.nodes.get_mut(&current) {
                node.needs_layout = false;
                stack.extend(node.children.iter().copied());
            }
        }
        self.subtree_stack = stack;
    }

    /// Cache lookup for [`LayoutCtx::layout_child`]: returns the stored size
    /// iff the node is clean and one of its two cache entries was laid out
    /// at exactly `constraints` (most-recent entry checked first).
    pub(crate) fn cached_size(&self, id: ElementId, constraints: BoxConstraints) -> Option<Size> {
        let node = self.nodes.get(&id)?;
        if node.needs_layout {
            return None;
        }
        if node.last_constraints == Some(constraints) {
            node.cached_size
        } else if node.prev_constraints == Some(constraints) {
            node.prev_cached_size
        } else {
            None
        }
    }

    /// Record a freshly-computed layout result, clearing `needs_layout` and
    /// storing the boundary flag. Lazily inserts the node (parent/depth are
    /// maintained separately by reconcile via [`Self::set_node`]).
    ///
    /// Two-entry cache maintenance (audit H4): recording under NEW
    /// constraints demotes the current entry into the `prev_*` slot instead
    /// of discarding it, so two-pass containers that alternate a child
    /// between two proposals keep both warm. A record that follows a
    /// `needs_layout` invalidation wipes the spare entry — anything
    /// computed before the invalidation is stale for the changed content
    /// (and the `last_*` slot is overwritten by this record, never demoted).
    pub(crate) fn record_layout(
        &mut self,
        id: ElementId,
        constraints: BoxConstraints,
        size: Size,
        is_relayout_boundary: bool,
    ) {
        let node = self
            .nodes
            .entry(id)
            .or_insert_with(|| LayoutNode::new(None, 0));
        if node.needs_layout {
            node.prev_constraints = None;
            node.prev_cached_size = None;
        } else if node.last_constraints != Some(constraints) {
            node.prev_constraints = node.last_constraints.take();
            node.prev_cached_size = node.cached_size.take();
        }
        node.last_constraints = Some(constraints);
        node.cached_size = Some(size);
        node.needs_layout = false;
        node.is_relayout_boundary = is_relayout_boundary;
    }

    // ---- Phase 6: container-driven incremental drain primitives ----
    //
    // The container holds the element tree and a `LayoutCtx`, which the owner
    // cannot, so the incremental driver lives there and drives the drain via
    // these primitives rather than the test-only closure-based `flush_layout`.

    /// Maintain a node's parent + depth during the layout walk. Idempotent:
    /// inserts the node if absent, otherwise updates only the topology links,
    /// leaving cache state (`last_constraints`, `cached_size`, `needs_layout`,
    /// boundary flag) untouched. Unlike [`Self::set_node`] it neither tracks a
    /// child list nor sets the boundary flag (that is `record_layout`'s job at
    /// measure time): it carries exactly what the `mark_needs_layout` walk
    /// (parent) and the drain's depth sort (depth) need. The subtree clear on
    /// relayout is handled by the relayout recursion itself (each re-measured
    /// node clears its own `needs_layout`), so no child list is required in
    /// production.
    pub(crate) fn link_parent(&mut self, id: ElementId, parent: Option<ElementId>, depth: u32) {
        let node = self
            .nodes
            .entry(id)
            .or_insert_with(|| LayoutNode::new(parent, depth));
        node.parent = parent;
        node.depth = depth;
    }

    /// Drain the relayout-boundary dirty-list into `drained` (which must be
    /// empty), shallowest-first. The caller re-lays each still-dirty boundary
    /// itself (it owns the tree + ctx), so this hands the boundaries out
    /// instead of invoking a relayout closure (cf. the test-only
    /// [`Self::flush_layout`]). `needs_layout` flags are left set; the caller
    /// clears each subtree as it relays it. Shallowest-first so a shallow
    /// boundary's relayout subsumes a deeper enqueued descendant (its
    /// `needs_layout` is cleared before the drain reaches it).
    ///
    /// The queue is swapped with `drained` rather than taken, so the caller's
    /// cleared buffer becomes the next frame's queue: with the caller
    /// retaining `drained`, the enqueue/drain cycle never allocates in steady
    /// state.
    pub(crate) fn drain_dirty_boundaries_into(&mut self, drained: &mut Vec<ElementId>) {
        debug_assert!(
            drained.is_empty(),
            "the boundary drain buffer must be cleared before it is swapped back in",
        );
        if self.nodes_needing_layout.is_empty() {
            return;
        }
        std::mem::swap(&mut self.nodes_needing_layout, drained);
        self.pending_boundaries.clear();
        drained.sort_by_key(|id| self.nodes.get(id).map_or(0, |n| n.depth));
    }

    /// Owned-`Vec` form of [`Self::drain_dirty_boundaries_into`] for tests.
    #[cfg(test)]
    pub(crate) fn take_dirty_boundaries(&mut self) -> Vec<ElementId> {
        let mut drained = Vec::new();
        self.drain_dirty_boundaries_into(&mut drained);
        drained
    }

    /// Whether `id`'s subtree still awaits relayout (set by
    /// `mark_needs_layout`, cleared by `record_layout` /
    /// `clear_subtree_needs_layout`). The drain skips boundaries already
    /// cleared by a shallower boundary's relayout.
    pub(crate) fn node_needs_layout(&self, id: ElementId) -> bool {
        self.nodes.get(&id).is_some_and(|n| n.needs_layout)
    }

    /// Register a disconnected topology root whose scoped owner will lay it
    /// out later in the frame. Registration is retained with the node and is
    /// cleared with the rest of the owner state on a full-layout reset.
    pub(crate) fn register_deferred_layout_root(&mut self, id: ElementId) {
        self.nodes
            .entry(id)
            .or_insert_with(|| LayoutNode::new(None, 0))
            .is_deferred_layout_root = true;
    }

    /// Whether `id` is explicitly owned by a later scoped layout driver.
    pub(crate) fn is_deferred_layout_root(&self, id: ElementId) -> bool {
        self.nodes
            .get(&id)
            .is_some_and(|node| node.is_deferred_layout_root)
    }

    /// Follow `id`'s retained parent links to the root of its layout topology.
    /// Overlay content is laid out through its own scoped context, so its root
    /// is intentionally disconnected from the reconciler's main layout root.
    pub(crate) fn layout_root(&self, id: ElementId) -> Option<ElementId> {
        let mut current = id;
        for _ in 0..=self.nodes.len() {
            let node = self.nodes.get(&current)?;
            match node.parent {
                Some(parent) => current = parent,
                None => return Some(current),
            }
        }
        None
    }

    /// Mark the complete retained path from `id` through its topology root.
    ///
    /// Unlike [`Self::mark_needs_layout`], this deliberately does not enqueue
    /// or mutate the pending-boundary list. The scoped layout owner that runs
    /// later in the frame will revisit the root and cache-miss along this path.
    pub(crate) fn promote_needs_layout_to_root(&mut self, id: ElementId) -> Option<ElementId> {
        let mut current = id;
        for _ in 0..=self.nodes.len() {
            let parent = {
                let node = self.nodes.get_mut(&current)?;
                node.needs_layout = true;
                node.parent
            };
            match parent {
                Some(parent) => current = parent,
                None => return Some(current),
            }
        }
        None
    }

    /// The constraints `id` was last laid out under — what to replay a dirty
    /// boundary at when re-laying it in isolation.
    pub(crate) fn last_constraints(&self, id: ElementId) -> Option<BoxConstraints> {
        self.nodes.get(&id).and_then(|n| n.last_constraints)
    }

    /// `(parent, depth)` for `id`, so the drain can position a `LayoutCtx` at
    /// the boundary's parent and keep the boundary's own topology consistent
    /// when it re-lays it.
    pub(crate) fn node_topology(&self, id: ElementId) -> Option<(Option<ElementId>, u32)> {
        self.nodes.get(&id).map(|n| (n.parent, n.depth))
    }
}

/// Derive whether a node is a *relayout boundary* (spec §6).
///
/// A boundary is a node whose own size cannot change in response to a
/// descendant's layout change, so `mark_needs_layout` stops propagating here
/// and enqueues this node instead of walking further up.
/// True when any of:
/// - its incoming constraints are tight (the size is forced), or
/// - it is `sized_by_parent` (size depends only on the constraints, not the
///   children), or
/// - its parent will not read its size (`!parent_uses_size`), so a size change
///   here cannot affect the parent's layout.
#[inline]
pub(crate) fn is_relayout_boundary(
    constraints: BoxConstraints,
    sized_by_parent: bool,
    parent_uses_size: bool,
) -> bool {
    constraints.is_tight() || sized_by_parent || !parent_uses_size
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interaction::ElementId;
    use crate::layout::{BoxConstraints, Size};
    use std::cell::RefCell;

    /// Build `root(boundary) → a → b(boundary) → c → d` at depths 0..=4.
    fn chain_with_mid_boundary() -> (LayoutOwner, [ElementId; 5]) {
        let mut owner = LayoutOwner::new();
        let ids = [
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
        ];
        let [root, a, b, c, d] = ids;
        owner.set_node(root, None, 0, true);
        owner.set_node(a, Some(root), 1, false);
        owner.set_node(b, Some(a), 2, true);
        owner.set_node(c, Some(b), 3, false);
        owner.set_node(d, Some(c), 4, false);
        (owner, ids)
    }

    fn tight() -> BoxConstraints {
        BoxConstraints::tight(Size::new(10.0, 10.0))
    }
    fn loose() -> BoxConstraints {
        BoxConstraints::loose(Size::new(10.0, 10.0))
    }

    #[test]
    fn retain_live_removes_dead_nodes_pending_ids_and_child_links() {
        let mut owner = LayoutOwner::new();
        let [root, live_child, dead_child] = [ElementId::new(), ElementId::new(), ElementId::new()];
        owner.set_node(root, None, 0, true);
        owner.set_node(live_child, Some(root), 1, true);
        owner.set_node(dead_child, Some(root), 1, true);
        owner.mark_needs_layout(live_child);
        owner.mark_needs_layout(dead_child);

        let live = FxHashSet::from_iter([root, live_child]);
        owner.retain_live(|id| live.contains(&id));

        assert_eq!(owner.node_ids_snapshot(), live);
        assert_eq!(owner.pending_layout_ids_snapshot(), vec![live_child]);
        assert_eq!(
            owner.pending_layout_set_snapshot(),
            FxHashSet::from_iter([live_child]),
        );
        assert_eq!(owner.nodes[&root].children, vec![live_child]);
    }

    #[test]
    fn forget_removes_node_pending_ids_and_child_link() {
        let mut owner = LayoutOwner::new();
        let [root, live_child, dead_child] = [ElementId::new(), ElementId::new(), ElementId::new()];
        owner.set_node(root, None, 0, true);
        owner.set_node(live_child, Some(root), 1, true);
        owner.set_node(dead_child, Some(root), 1, true);
        owner.mark_needs_layout(dead_child);
        owner.mark_needs_layout(live_child);

        owner.forget(dead_child);

        assert_eq!(
            owner.node_ids_snapshot(),
            FxHashSet::from_iter([root, live_child]),
        );
        assert_eq!(owner.pending_layout_ids_snapshot(), vec![live_child]);
        assert_eq!(
            owner.pending_layout_set_snapshot(),
            FxHashSet::from_iter([live_child]),
            "the queue and its membership set must stay in sync",
        );
        assert_eq!(owner.nodes[&root].children, vec![live_child]);

        // Unknown (and already-forgotten) ids are a no-op.
        owner.forget(ElementId::new());
        owner.forget(dead_child);
        assert_eq!(
            owner.node_ids_snapshot(),
            FxHashSet::from_iter([root, live_child]),
        );
        assert_eq!(owner.take_dirty_boundaries(), vec![live_child]);
    }

    #[test]
    fn forgotten_id_marks_are_a_no_op() {
        let (mut owner, [_root, _a, _b, c, d]) = chain_with_mid_boundary();
        owner.forget(d);
        owner.mark_needs_layout(d);
        assert!(
            owner.take_dirty_boundaries().is_empty(),
            "a retired id must not dirty the live ancestors it used to link to",
        );
        assert!(!owner.node_needs_layout(c));
    }

    /// Every incremental frame marks, drains, and clears at least one
    /// boundary. Once the swapped queue buffers and the subtree stack have
    /// grown, that cycle must not allocate.
    #[test]
    fn incremental_drain_cycle_does_not_allocate_in_steady_state() {
        use crate::alloc_counter::AllocSnapshot;

        let (mut owner, [_root, _a, boundary, _c, leaf]) = chain_with_mid_boundary();
        let mut drained = Vec::new();
        let cycle = |owner: &mut LayoutOwner, drained: &mut Vec<ElementId>| {
            owner.mark_needs_layout(leaf);
            owner.drain_dirty_boundaries_into(drained);
            assert_eq!(drained.as_slice(), [boundary]);
            for &id in drained.iter() {
                owner.clear_subtree_needs_layout(id);
            }
            drained.clear();
        };
        // Warm both ping-pong buffers and the subtree stack.
        for _ in 0..3 {
            cycle(&mut owner, &mut drained);
        }

        let before = AllocSnapshot::current_thread();
        for _ in 0..64 {
            cycle(&mut owner, &mut drained);
        }
        let delta = AllocSnapshot::current_thread().delta_since(before);
        assert_eq!(
            (delta.allocs, delta.deallocs),
            (0, 0),
            "steady-state mark/drain/clear must reuse retained buffers",
        );
    }

    /// Layout-time recycling retires one record and inserts a fresh one per
    /// recycled cell. With retirement forgetting the dead record, sustained
    /// churn stays bounded: the table's removal tombstones are reclaimed by
    /// in-place rehashes once load settles at or below half capacity, so at
    /// most one growth occurs no matter how long the churn runs. Without
    /// `forget`, every cycle would add a record and the table would keep
    /// doubling.
    #[test]
    fn retirement_churn_keeps_the_owner_bounded() {
        use crate::alloc_counter::AllocSnapshot;

        const LIVE: usize = 48;
        const CYCLES: usize = 4096;
        let mut owner = LayoutOwner::new();
        let root = ElementId::new();
        owner.link_parent(root, None, 0);
        // Sized for the peak so the fixture's own queue never reallocates
        // inside the measured window.
        let mut cells = std::collections::VecDeque::with_capacity(LIVE + 1);
        for _ in 0..LIVE {
            let id = ElementId::new();
            owner.link_parent(id, Some(root), 1);
            owner.record_layout(id, tight(), Size::new(10.0, 10.0), true);
            cells.push_back(id);
        }

        let before = AllocSnapshot::current_thread();
        for _ in 0..CYCLES {
            let fresh = ElementId::new();
            owner.link_parent(fresh, Some(root), 1);
            owner.record_layout(fresh, tight(), Size::new(10.0, 10.0), true);
            cells.push_back(fresh);
            owner.forget(cells.pop_front().expect("live cells"));
        }
        let delta = AllocSnapshot::current_thread().delta_since(before);

        assert_eq!(owner.nodes.len(), LIVE + 1);
        assert!(
            delta.allocs <= 1,
            "{} allocations over {CYCLES} retire/insert cycles: the owner is growing",
            delta.allocs,
        );
    }

    /// Whole-window churn, as a big view swap or a deep jump in a
    /// virtualized grid produces it: each pass lays out a fresh window and
    /// the retirement drain then forgets the previous one. The removal
    /// tombstones decide the pass at which the table doubles again, so that
    /// pass must depend on the ids alone. Owners fed the same ids must take
    /// the same capacity path and grow at the same pass; a hasher seeded per
    /// instance moves the doubling (a realloc plus a full rehash) to
    /// whichever frame the seed picks and makes fixed-sample allocation
    /// counts nondeterministic. `WINDOW` and `PASSES` are tuned so that the
    /// tombstone rule of std's hash table (hashbrown, which moves with the
    /// toolchain) produces a second doubling, at pass 9 today; if a
    /// toolchain upgrade trips the vacuity guard, retune them rather than
    /// weaken the guard.
    #[test]
    fn whole_window_churn_grows_at_the_same_pass_for_the_same_ids() {
        use crate::alloc_counter::AllocSnapshot;

        const OWNERS: usize = 16;
        const WINDOW: u64 = 800;
        const PASSES: u64 = 24;
        // Raw ids far above anything the process mints, so every owner
        // sees exactly the same keys.
        const FIRST_ID: u64 = 1 << 40;

        // A fixed-key SipHash would pass the checks below too; the table
        // must also keep the fast hasher.
        let _: &rustc_hash::FxBuildHasher = LayoutOwner::new().nodes.hasher();

        let window = |pass: u64| {
            (0..WINDOW).map(move |slot| ElementId::from_raw(FIRST_ID + pass * WINDOW + slot))
        };
        // Capacity after each pass and the bytes the pass allocated. Only
        // the table allocates here: records start with an empty child list.
        let churn = || {
            let mut owner = LayoutOwner::new();
            let root = ElementId::from_raw(FIRST_ID - 1);
            owner.link_parent(root, None, 0);
            let lay_out = |owner: &mut LayoutOwner, pass: u64| {
                for id in window(pass) {
                    owner.link_parent(id, Some(root), 1);
                    owner.record_layout(id, tight(), Size::new(10.0, 10.0), true);
                }
            };
            lay_out(&mut owner, 0);
            (1..=PASSES)
                .map(|pass| {
                    let before = AllocSnapshot::current_thread();
                    lay_out(&mut owner, pass);
                    for id in window(pass - 1) {
                        owner.forget(id);
                    }
                    let delta = AllocSnapshot::current_thread().delta_since(before);
                    (owner.nodes.capacity(), delta.alloc_bytes)
                })
                .collect::<Vec<_>>()
        };
        let paths: Vec<_> = (0..OWNERS).map(|_| churn()).collect();
        let growth_passes: Vec<Vec<usize>> = paths
            .iter()
            .map(|path| {
                (1..)
                    .zip(path)
                    .filter(|(_, (_, bytes))| *bytes > 0)
                    .map(|(pass, _)| pass)
                    .collect()
            })
            .collect();

        assert!(
            growth_passes[0].iter().any(|&pass| pass > 1),
            "the churn must reach a tombstone-driven doubling after the first \
             pass, or this test checks nothing: {:?}",
            growth_passes[0],
        );
        assert!(
            growth_passes
                .iter()
                .all(|passes| *passes == growth_passes[0]),
            "owners fed the same ids grew at different passes: {growth_passes:?}",
        );
        assert!(
            paths.iter().all(|path| *path == paths[0]),
            "owners fed the same ids took different capacity paths",
        );
    }

    #[test]
    fn retain_live_preserves_live_cache_and_exact_pending_membership() {
        let mut owner = LayoutOwner::new();
        let [root, cached, pending_a, pending_b, dead_pending] = [
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
        ];
        owner.set_node(root, None, 0, true);
        owner.set_node(cached, Some(root), 1, false);
        owner.set_node(pending_a, None, 0, true);
        owner.set_node(pending_b, None, 0, true);
        owner.set_node(dead_pending, None, 0, true);
        let constraints = BoxConstraints::tight(Size::new(24.0, 16.0));
        let cached_size = Size::new(24.0, 16.0);
        owner.record_layout(cached, constraints, cached_size, false);
        owner.mark_needs_layout(pending_b);
        owner.mark_needs_layout(dead_pending);
        owner.mark_needs_layout(pending_a);

        let live = FxHashSet::from_iter([root, cached, pending_a, pending_b]);
        owner.retain_live(|id| live.contains(&id));

        assert_eq!(owner.node_ids_snapshot(), live);
        assert_eq!(
            owner.pending_layout_ids_snapshot(),
            vec![pending_b, pending_a],
        );
        assert_eq!(
            owner.pending_layout_set_snapshot(),
            FxHashSet::from_iter([pending_a, pending_b]),
        );
        assert_eq!(owner.cached_size(cached, constraints), Some(cached_size));
    }

    #[test]
    fn tight_constraints_are_always_a_boundary() {
        // tight forces the size, so a descendant change can't resize us
        assert!(is_relayout_boundary(tight(), false, true));
        assert!(is_relayout_boundary(tight(), true, true));
        assert!(is_relayout_boundary(tight(), false, false));
    }

    #[test]
    fn sized_by_parent_is_a_boundary_even_under_a_size_reading_parent() {
        assert!(is_relayout_boundary(loose(), true, true));
    }

    #[test]
    fn parent_not_reading_size_is_a_boundary() {
        assert!(is_relayout_boundary(loose(), false, false));
    }

    #[test]
    fn loose_child_sized_by_children_under_size_reading_parent_is_not_a_boundary() {
        // the only configuration that lets layout-dirtiness propagate upward
        assert!(!is_relayout_boundary(loose(), false, true));
    }

    // ---- LayoutOwner: mark_needs_layout walk + flush_layout dirty-list ----

    #[test]
    fn mark_walks_to_nearest_boundary_and_enqueues_it() {
        let (mut owner, [root, a, b, c, d]) = chain_with_mid_boundary();
        owner.mark_needs_layout(d);
        // nearest boundary at-or-above d is b
        assert_eq!(owner.nodes_needing_layout, vec![b]);
        // needs_layout set along the path d..=b, but not above the boundary
        assert!(owner.nodes[&d].needs_layout);
        assert!(owner.nodes[&c].needs_layout);
        assert!(owner.nodes[&b].needs_layout);
        assert!(!owner.nodes[&a].needs_layout);
        assert!(!owner.nodes[&root].needs_layout);
    }

    #[test]
    fn marking_twice_enqueues_once() {
        let (mut o, [_, _, _, _, d]) = chain_with_mid_boundary();
        o.mark_needs_layout(d);
        o.mark_needs_layout(d);
        assert_eq!(o.nodes_needing_layout.len(), 1);
    }

    #[test]
    fn flush_relays_only_the_marked_boundary_subtree() {
        let (mut o, [_root, _a, b, _c, d]) = chain_with_mid_boundary();
        o.mark_needs_layout(d);
        let calls = RefCell::new(Vec::new());
        o.flush_layout(|id| calls.borrow_mut().push(id));
        assert_eq!(*calls.borrow(), vec![b]);
        assert!(o.nodes_needing_layout.is_empty());
        assert!(!o.nodes[&d].needs_layout);
        assert!(!o.nodes[&b].needs_layout);
    }

    #[test]
    fn observing_boundary_subsumes_dirty_descendant_boundary() {
        let mut owner = LayoutOwner::new();
        let root = ElementId::new();
        let table = ElementId::new();
        let grid = ElementId::new();
        owner.set_node(root, None, 0, true);
        owner.set_node(table, Some(root), 1, true);
        owner.set_node(grid, Some(table), 2, true);
        owner.set_observes_descendant_layout(table, true);

        owner.mark_needs_layout(grid);
        let calls = RefCell::new(Vec::new());
        owner.flush_layout(|id| calls.borrow_mut().push(id));

        assert_eq!(*calls.borrow(), vec![table]);
        assert!(!owner.nodes[&grid].needs_layout);
    }

    #[test]
    fn observing_ancestor_marks_a_contiguous_path_and_preserves_clean_siblings() {
        let mut owner = LayoutOwner::new();
        let [
            root,
            coordinator,
            wrapper,
            inner,
            leaf,
            branch_sibling,
            root_sibling,
        ] = [
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
        ];
        owner.set_node(root, None, 0, true);
        owner.set_node(coordinator, Some(root), 1, false);
        owner.set_node(wrapper, Some(coordinator), 2, true);
        owner.set_node(inner, Some(wrapper), 3, false);
        owner.set_node(leaf, Some(inner), 4, true);
        owner.set_node(branch_sibling, Some(wrapper), 3, true);
        owner.set_node(root_sibling, Some(root), 1, true);
        owner.set_observes_descendant_layout(coordinator, true);

        owner.mark_needs_layout(leaf);

        assert!(owner.nodes[&root].needs_layout);
        assert!(owner.nodes[&coordinator].needs_layout);
        assert!(owner.nodes[&wrapper].needs_layout);
        assert!(owner.nodes[&inner].needs_layout);
        assert!(owner.nodes[&leaf].needs_layout);
        assert!(!owner.nodes[&branch_sibling].needs_layout);
        assert!(!owner.nodes[&root_sibling].needs_layout);
        assert_eq!(
            owner.take_dirty_boundaries(),
            vec![root],
            "the coordinator's outer boundary must subsume crossed inner boundaries",
        );
    }

    #[test]
    fn coordinator_scan_terminates_on_cyclic_topology() {
        let mut owner = LayoutOwner::new();
        let [a, b] = [ElementId::new(), ElementId::new()];
        owner.set_node(a, Some(b), 0, false);
        owner.set_node(b, Some(a), 1, false);
        owner.set_observes_descendant_layout(b, true);

        owner.mark_needs_layout(a);

        assert_eq!(
            owner.take_dirty_boundaries(),
            vec![a],
            "a malformed topology must enqueue the live source for full-pass fallback",
        );
        assert!(owner.nodes[&a].needs_layout);
    }

    #[test]
    fn coordinator_scan_tolerates_a_missing_parent_link() {
        let mut owner = LayoutOwner::new();
        let [missing, coordinator, leaf] = [ElementId::new(), ElementId::new(), ElementId::new()];
        owner.set_node(coordinator, Some(missing), 1, false);
        owner.set_node(leaf, Some(coordinator), 2, true);
        owner.set_observes_descendant_layout(coordinator, true);

        owner.mark_needs_layout(leaf);

        assert_eq!(owner.take_dirty_boundaries(), vec![leaf]);
        assert!(owner.nodes[&leaf].needs_layout);
    }

    #[test]
    fn highest_observing_ancestor_subsumes_nested_coordinators() {
        let mut owner = LayoutOwner::new();
        let [root, outer, middle, inner, wrapper, leaf] = [
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
        ];
        owner.set_node(root, None, 0, true);
        owner.set_node(outer, Some(root), 1, false);
        owner.set_node(middle, Some(outer), 2, true);
        owner.set_node(inner, Some(middle), 3, true);
        owner.set_node(wrapper, Some(inner), 4, true);
        owner.set_node(leaf, Some(wrapper), 5, true);
        owner.set_observes_descendant_layout(outer, true);
        owner.set_observes_descendant_layout(inner, true);

        owner.mark_needs_layout(leaf);

        for id in [root, outer, middle, inner, wrapper, leaf] {
            assert!(owner.nodes[&id].needs_layout, "{id:?} must be dirty");
        }
        assert_eq!(owner.take_dirty_boundaries(), vec![root]);
    }

    #[test]
    fn already_dirty_path_reenqueues_after_pending_drain() {
        let (mut owner, [_root, _a, boundary, _c, leaf]) = chain_with_mid_boundary();
        owner.mark_needs_layout(leaf);
        assert_eq!(owner.take_dirty_boundaries(), vec![boundary]);
        assert!(owner.nodes[&leaf].needs_layout);
        assert!(owner.nodes[&boundary].needs_layout);

        owner.mark_needs_layout(leaf);

        assert_eq!(
            owner.take_dirty_boundaries(),
            vec![boundary],
            "a drained-but-still-dirty path must be eligible for a new pending pass",
        );
    }

    #[test]
    fn quiet_frame_does_zero_layout_work() {
        let (mut o, _) = chain_with_mid_boundary();
        let calls = RefCell::new(Vec::new());
        o.flush_layout(|id| calls.borrow_mut().push(id));
        assert!(calls.borrow().is_empty());
    }

    #[test]
    fn shallower_boundary_subsumes_deeper_one() {
        // root(b,0) → b1(b,1) → x(_,2) → b2(b,3) → y(_,4)
        let mut o = LayoutOwner::new();
        let [root, b1, x, b2, y] = [
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
        ];
        o.set_node(root, None, 0, true);
        o.set_node(b1, Some(root), 1, true);
        o.set_node(x, Some(b1), 2, false);
        o.set_node(b2, Some(x), 3, true);
        o.set_node(y, Some(b2), 4, false);
        o.mark_needs_layout(y); // enqueues b2
        o.mark_needs_layout(x); // enqueues b1
        let calls = RefCell::new(Vec::new());
        o.flush_layout(|id| calls.borrow_mut().push(id));
        // laying out the shallower b1 clears b2's subtree, so b2 is skipped
        assert_eq!(*calls.borrow(), vec![b1]);
    }

    #[test]
    fn sibling_boundaries_each_relayout() {
        // root(b,0) → b1(b,1) → u(_,2);  root → b2(b,1) → v(_,2)
        let mut o = LayoutOwner::new();
        let [root, b1, u, b2, v] = [
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
        ];
        o.set_node(root, None, 0, true);
        o.set_node(b1, Some(root), 1, true);
        o.set_node(u, Some(b1), 2, false);
        o.set_node(b2, Some(root), 1, true);
        o.set_node(v, Some(b2), 2, false);
        o.mark_needs_layout(u);
        o.mark_needs_layout(v);
        let calls = RefCell::new(Vec::new());
        o.flush_layout(|id| calls.borrow_mut().push(id));
        let mut got = calls.borrow().clone();
        got.sort_by_key(ElementId::raw);
        let mut want = vec![b1, b2];
        want.sort_by_key(ElementId::raw);
        assert_eq!(got, want);
    }

    // ---- Phase 6 wiring primitives (container-driven incremental drain) ----

    #[test]
    fn link_parent_threads_topology() {
        let mut o = LayoutOwner::new();
        let [root, a, b] = [ElementId::new(), ElementId::new(), ElementId::new()];
        o.link_parent(root, None, 0);
        o.link_parent(a, Some(root), 1);
        o.link_parent(b, Some(a), 2);
        assert_eq!(o.node_topology(root), Some((None, 0)));
        assert_eq!(o.node_topology(a), Some((Some(root), 1)));
        assert_eq!(o.node_topology(b), Some((Some(a), 2)));
        assert_eq!(o.node_topology(ElementId::new()), None);
    }

    #[test]
    fn link_parent_is_idempotent_and_preserves_cache_state() {
        let mut o = LayoutOwner::new();
        let id = ElementId::new();
        o.link_parent(id, None, 0);
        let c = tight();
        o.record_layout(id, c, Size::new(10.0, 10.0), true);
        // Re-linking (e.g. a later frame's walk) must not wipe cache state.
        o.link_parent(id, None, 0);
        assert_eq!(o.last_constraints(id), Some(c));
        assert_eq!(o.cached_size(id, c), Some(Size::new(10.0, 10.0)));
        assert!(!o.node_needs_layout(id));
    }

    #[test]
    fn take_dirty_boundaries_drains_shallowest_first() {
        let (mut o, [_root, _a, b, _c, d]) = chain_with_mid_boundary();
        // Add a second, shallower boundary path to exercise ordering.
        o.mark_needs_layout(d); // enqueues b (depth 2)
        let drained = o.take_dirty_boundaries();
        assert_eq!(drained, vec![b]);
        // The dirty-list is now empty (drained).
        assert!(o.take_dirty_boundaries().is_empty());
        // needs_layout flags are NOT cleared by take (the caller relays + clears).
        assert!(o.node_needs_layout(d));
        assert!(o.node_needs_layout(b));
    }

    #[test]
    fn layout_owner_promotes_foreign_boundary_to_its_root() {
        let mut owner = LayoutOwner::new();
        let [main_root, overlay_root, intermediate, boundary, leaf] = [
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
        ];
        owner.set_node(main_root, None, 0, true);
        owner.set_node(overlay_root, None, 0, true);
        owner.set_node(intermediate, Some(overlay_root), 1, false);
        owner.set_node(boundary, Some(intermediate), 2, true);
        owner.set_node(leaf, Some(boundary), 3, false);

        owner.mark_needs_layout(leaf);
        let drained = owner.take_dirty_boundaries();
        let [boundary] = drained.as_slice() else {
            panic!("overlay leaf must enqueue exactly its nearest boundary");
        };
        let boundary = *boundary;

        assert_eq!(owner.layout_root(boundary), Some(overlay_root));
        assert_eq!(
            owner.promote_needs_layout_to_root(boundary),
            Some(overlay_root)
        );
        assert!(owner.node_needs_layout(boundary));
        assert!(owner.node_needs_layout(intermediate));
        assert!(owner.node_needs_layout(overlay_root));
        assert!(!owner.node_needs_layout(main_root));
        assert!(
            owner.take_dirty_boundaries().is_empty(),
            "promotion must not enqueue a second direct replay"
        );
    }

    #[test]
    fn cyclic_topology_returns_none_for_root_lookup_and_promotion() {
        let mut owner = LayoutOwner::new();
        let [a, b] = [ElementId::new(), ElementId::new()];
        owner.link_parent(a, Some(b), 0);
        owner.link_parent(b, Some(a), 1);

        assert_eq!(owner.layout_root(a), None);
        assert_eq!(owner.promote_needs_layout_to_root(a), None);
    }

    #[test]
    fn deferred_layout_root_registration_is_explicit() {
        let mut owner = LayoutOwner::new();
        let [
            registered_root,
            registered_boundary,
            unregistered_root,
            unregistered_boundary,
        ] = [
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
        ];
        owner.set_node(registered_root, None, 0, true);
        owner.set_node(registered_boundary, Some(registered_root), 1, true);
        owner.set_node(unregistered_root, None, 0, true);
        owner.set_node(unregistered_boundary, Some(unregistered_root), 1, true);

        owner.register_deferred_layout_root(registered_root);

        let registered_owner = owner
            .layout_root(registered_boundary)
            .expect("registered topology has a root");
        let unregistered_owner = owner
            .layout_root(unregistered_boundary)
            .expect("unregistered topology has a root");
        assert!(owner.is_deferred_layout_root(registered_owner));
        assert!(!owner.is_deferred_layout_root(unregistered_owner));
    }

    #[test]
    fn drain_primitives_skip_subsumed_boundary() {
        // root(b,0) → b1(b,1) → x(_,2) → b2(b,3) → y(_,4)
        let mut o = LayoutOwner::new();
        let [root, b1, x, b2, y] = [
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
        ];
        o.set_node(root, None, 0, true);
        o.set_node(b1, Some(root), 1, true);
        o.set_node(x, Some(b1), 2, false);
        o.set_node(b2, Some(x), 3, true);
        o.set_node(y, Some(b2), 4, false);
        o.mark_needs_layout(y); // enqueues b2
        o.mark_needs_layout(x); // enqueues b1
        // Mirror the container's drain loop: relay each still-dirty boundary,
        // modelling the real relayout's subtree clear.
        let mut relaid = Vec::new();
        for id in o.take_dirty_boundaries() {
            if o.node_needs_layout(id) {
                relaid.push(id);
                o.clear_subtree_needs_layout(id);
            }
        }
        // Shallower b1's subtree clear subsumes the deeper b2.
        assert_eq!(relaid, vec![b1]);
    }

    /// Audit H5: the relayout-boundary enqueue dedups in O(1). This pins
    /// the two observable properties the membership index must preserve:
    /// repeated marks enqueue once, and the drain stays shallowest-first
    /// with insertion order breaking depth ties.
    #[test]
    fn boundary_enqueue_dedups_and_preserves_drain_order() {
        // root(b,0) with three same-depth boundary children and one deeper
        // boundary below the first.
        let mut o = LayoutOwner::new();
        let [root, b1, b2, b3] = [
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
            ElementId::new(),
        ];
        let deep = ElementId::new();
        o.set_node(root, None, 0, true);
        o.set_node(b1, Some(root), 1, true);
        o.set_node(b2, Some(root), 1, true);
        o.set_node(b3, Some(root), 1, true);
        o.set_node(deep, Some(b1), 2, true);

        // Mark the deep boundary FIRST, then the depth-1 siblings out of
        // id order, marking b2 repeatedly.
        o.mark_needs_layout(deep);
        o.mark_needs_layout(b2);
        o.mark_needs_layout(b2);
        o.mark_needs_layout(b1);
        o.mark_needs_layout(b2);
        o.mark_needs_layout(b3);

        // Dedup: each boundary exactly once. Order: shallowest-first, with
        // insertion order (b2, b1, b3) breaking the depth-1 tie; the deep
        // boundary drains last despite being marked first.
        assert_eq!(o.take_dirty_boundaries(), vec![b2, b1, b3, deep]);

        // The drain resets the membership index too: re-marking after a
        // drain re-enqueues.
        o.clear_subtree_needs_layout(root);
        o.mark_needs_layout(b2);
        assert_eq!(o.take_dirty_boundaries(), vec![b2]);
    }

    // ---- Two-entry (constraints → size) cache (audit H4) ----

    #[test]
    fn two_entry_cache_keeps_both_alternating_proposals() {
        let mut o = LayoutOwner::new();
        let id = ElementId::new();
        let c_measure = loose();
        let c_final = tight();
        let measured = Size::new(4.0, 4.0);
        let grown = Size::new(10.0, 10.0);

        // The two-pass pattern: measure under loose, finalize under tight.
        o.record_layout(id, c_measure, measured, false);
        o.record_layout(id, c_final, grown, false);

        // Both proposals stay warm — the next relayout's measure pass must
        // not be evicted by the final pass's record.
        assert_eq!(o.cached_size(id, c_final), Some(grown));
        assert_eq!(o.cached_size(id, c_measure), Some(measured));

        // A third distinct proposal evicts the OLDEST entry only.
        let c_third = BoxConstraints::tight(Size::new(20.0, 20.0));
        let third = Size::new(20.0, 20.0);
        o.record_layout(id, c_third, third, false);
        assert_eq!(o.cached_size(id, c_third), Some(third));
        assert_eq!(o.cached_size(id, c_final), Some(grown), "demoted, kept");
        assert_eq!(o.cached_size(id, c_measure), None, "oldest evicted");
    }

    #[test]
    fn re_recording_same_constraints_does_not_clobber_the_spare_entry() {
        let mut o = LayoutOwner::new();
        let id = ElementId::new();
        o.record_layout(id, loose(), Size::new(4.0, 4.0), false);
        o.record_layout(id, tight(), Size::new(10.0, 10.0), false);
        // Same-constraints re-record updates in place; the spare survives.
        o.record_layout(id, tight(), Size::new(10.0, 10.0), false);
        assert_eq!(o.cached_size(id, loose()), Some(Size::new(4.0, 4.0)));
    }

    #[test]
    fn invalidation_blocks_both_entries_and_wipes_the_spare_on_re_record() {
        let mut o = LayoutOwner::new();
        let id = ElementId::new();
        o.set_node(id, None, 0, true);
        o.record_layout(id, loose(), Size::new(4.0, 4.0), true);
        o.record_layout(id, tight(), Size::new(10.0, 10.0), true);

        o.mark_needs_layout(id);
        // A dirty node serves NEITHER entry.
        assert_eq!(o.cached_size(id, loose()), None);
        assert_eq!(o.cached_size(id, tight()), None);

        // The first record after the invalidation wipes the spare: the
        // pre-invalidation tight() size is stale for the changed content
        // and must not resurface.
        o.record_layout(id, loose(), Size::new(5.0, 5.0), true);
        assert_eq!(o.cached_size(id, loose()), Some(Size::new(5.0, 5.0)));
        assert_eq!(o.cached_size(id, tight()), None, "stale entry wiped");
    }

    #[test]
    fn last_constraints_and_node_needs_layout_track_record_and_mark() {
        let (mut o, [_root, _a, b, _c, d]) = chain_with_mid_boundary();
        let c = loose();
        o.record_layout(d, c, Size::new(3.0, 3.0), false);
        assert_eq!(o.last_constraints(d), Some(c));
        assert!(!o.node_needs_layout(d));
        o.mark_needs_layout(d);
        assert!(o.node_needs_layout(d));
        // marking d enqueues its nearest boundary b, not d itself
        assert!(o.node_needs_layout(b));
    }
}

/// Validates the exact borrow + cache + recursion pattern that the real
/// `LayoutCtx::layout_child` will use against `ElementNode`/`AnyElement` — but
/// against a faithful structural mock, BEFORE the `Element` trait is cut, so the
/// lifetime-sensitive keystone is proven while the crate still compiles. The
/// real implementation in Phase 3 is a type-swap of `MockCtx::layout_child`:
/// `MockNode → ElementNode`, `dyn MockElement → dyn AnyElement`.
#[cfg(test)]
mod layout_child_pattern {
    use super::*;
    use crate::interaction::ElementId;
    use crate::layout::{BoxConstraints, Size};
    use std::cell::Cell;
    use std::rc::Rc;

    /// Mirrors the post-rip `Element` layout surface.
    trait MockElement {
        fn id(&self) -> ElementId;
        fn sized_by_parent(&self) -> bool {
            false
        }
        fn layout(&mut self, constraints: BoxConstraints, ctx: &mut MockCtx) -> Size;
    }

    /// Mirrors `ElementNode { inner: Box<dyn AnyElement> }`.
    struct MockNode {
        inner: Box<dyn MockElement>,
    }

    /// Mirrors the real `LayoutCtx { owner: &mut LayoutOwner, .. }`.
    struct MockCtx<'a> {
        owner: &'a mut LayoutOwner,
    }

    impl MockCtx<'_> {
        /// The keystone: cache hit short-circuits; miss recurses with a
        /// re-borrowed owner and records the result + boundary flag.
        fn layout_child(
            &mut self,
            child: &mut MockNode,
            constraints: BoxConstraints,
            parent_uses_size: bool,
        ) -> Size {
            let id = child.inner.id();
            // Cache hit: same constraints and not dirty → return stored size.
            if let Some(node) = self.owner.nodes.get(&id)
                && !node.needs_layout
                && node.last_constraints == Some(constraints)
                && let Some(size) = node.cached_size
            {
                return size;
            }
            // Miss: recurse into the child with a re-borrowed owner (the
            // lifetime-sensitive bit — disjoint from `child`).
            let sized_by_parent = child.inner.sized_by_parent();
            let size = {
                let mut child_ctx = MockCtx {
                    owner: &mut *self.owner,
                };
                child.inner.layout(constraints, &mut child_ctx)
            };
            let size = constraints.constrain(size);
            let boundary = is_relayout_boundary(constraints, sized_by_parent, parent_uses_size);
            let node = self
                .owner
                .nodes
                .entry(id)
                .or_insert_with(|| LayoutNode::new(None, 0));
            node.last_constraints = Some(constraints);
            node.cached_size = Some(size);
            node.needs_layout = false;
            node.is_relayout_boundary = boundary;
            size
        }
    }

    /// A leaf whose size comes from the constraints; records layout calls.
    struct MockLeaf {
        id: ElementId,
        natural: Size,
        layout_calls: Rc<Cell<u32>>,
    }
    impl MockElement for MockLeaf {
        fn id(&self) -> ElementId {
            self.id
        }
        fn sized_by_parent(&self) -> bool {
            true
        }
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut MockCtx) -> Size {
            self.layout_calls.set(self.layout_calls.get() + 1);
            constraints.constrain(self.natural)
        }
    }

    /// A container that lays out children left-to-right (mirrors a real
    /// container's single-pass measure+position loop).
    struct MockRow {
        id: ElementId,
        children: Vec<MockNode>,
    }
    impl MockElement for MockRow {
        fn id(&self) -> ElementId {
            self.id
        }
        fn layout(&mut self, constraints: BoxConstraints, ctx: &mut MockCtx) -> Size {
            let mut width = 0.0_f32;
            let mut height = 0.0_f32;
            // Borrow shape mirrors the real container: `self.children` mut +
            // `ctx` (owner) are disjoint, so this compiles without juggling.
            for child in &mut self.children {
                let child_c = BoxConstraints::loose(constraints.max);
                let s = ctx.layout_child(child, child_c, true);
                width += s.width;
                height = height.max(s.height);
            }
            constraints.constrain(Size::new(width, height))
        }
    }

    fn leaf(natural: Size, calls: &Rc<Cell<u32>>) -> MockNode {
        MockNode {
            inner: Box::new(MockLeaf {
                id: ElementId::new(),
                natural,
                layout_calls: calls.clone(),
            }),
        }
    }

    #[test]
    fn nested_layout_recurses_and_sums_children() {
        let mut owner = LayoutOwner::new();
        let calls = Rc::new(Cell::new(0));
        let mut root = MockNode {
            inner: Box::new(MockRow {
                id: ElementId::new(),
                children: vec![
                    leaf(Size::new(30.0, 10.0), &calls),
                    leaf(Size::new(20.0, 15.0), &calls),
                ],
            }),
        };
        let mut ctx = MockCtx { owner: &mut owner };
        let size = ctx.layout_child(
            &mut root,
            BoxConstraints::loose(Size::new(500.0, 500.0)),
            true,
        );
        assert_eq!(size, Size::new(50.0, 15.0));
        assert_eq!(calls.get(), 2, "both leaves laid out exactly once");
    }

    #[test]
    fn cache_hit_skips_recursion_and_records_boundary() {
        let mut owner = LayoutOwner::new();
        let calls = Rc::new(Cell::new(0));
        let leaf_id = ElementId::new();
        let mut node = MockNode {
            inner: Box::new(MockLeaf {
                id: leaf_id,
                natural: Size::new(40.0, 40.0),
                layout_calls: calls.clone(),
            }),
        };
        let c = BoxConstraints::loose(Size::new(100.0, 100.0));
        let mut ctx = MockCtx { owner: &mut owner };
        let s1 = ctx.layout_child(&mut node, c, true);
        let s2 = ctx.layout_child(&mut node, c, true); // same constraints → cache hit
        assert_eq!(s1, s2);
        assert_eq!(calls.get(), 1, "second call was a cache hit");
        // sized_by_parent leaf is recorded as a relayout boundary
        assert!(owner.nodes[&leaf_id].is_relayout_boundary);
    }

    #[test]
    fn dirty_node_misses_cache() {
        let mut owner = LayoutOwner::new();
        let calls = Rc::new(Cell::new(0));
        let leaf_id = ElementId::new();
        let mut node = MockNode {
            inner: Box::new(MockLeaf {
                id: leaf_id,
                natural: Size::new(40.0, 40.0),
                layout_calls: calls.clone(),
            }),
        };
        let c = BoxConstraints::loose(Size::new(100.0, 100.0));
        {
            let mut ctx = MockCtx { owner: &mut owner };
            ctx.layout_child(&mut node, c, true);
        }
        owner.nodes.get_mut(&leaf_id).unwrap().needs_layout = true;
        {
            let mut ctx = MockCtx { owner: &mut owner };
            ctx.layout_child(&mut node, c, true);
        }
        assert_eq!(calls.get(), 2, "dirty node was re-laid-out");
    }

    #[test]
    fn different_constraints_miss_cache() {
        let mut owner = LayoutOwner::new();
        let calls = Rc::new(Cell::new(0));
        let mut node = leaf(Size::new(40.0, 40.0), &calls);
        let mut ctx = MockCtx { owner: &mut owner };
        ctx.layout_child(
            &mut node,
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            true,
        );
        ctx.layout_child(
            &mut node,
            BoxConstraints::loose(Size::new(50.0, 50.0)),
            true,
        );
        assert_eq!(calls.get(), 2, "constraint change forced a re-layout");
    }
}
